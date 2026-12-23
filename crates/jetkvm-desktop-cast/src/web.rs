//! The web server through which a TV finds out about this computer, pairs with it, and
//! launches the stream.
//!
//! Plain HTTP only tells who the computer is and carries the pairing, which protects itself.
//! Everything else needs HTTPS with the certificate of a paired TV.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode, Uri};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, UnixTime};
use tokio_rustls::rustls::server::danger::{ClientCertVerified, ClientCertVerifier};

use crate::host::{Host, Launch};
use crate::identity::Certificate;
use crate::pairing::Pairing;
use crate::{Codec, HTTP_PORT, HTTPS_PORT, RTSP_PORT};

/// How many connections are served at once, over both ports.
const CONNECTIONS: usize = 16;
/// How long a TV may take for its next request, or for the start of TLS before the first.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the user may take to read a PIN off the TV and type it.
const PIN_TIMEOUT: Duration = Duration::from_secs(180);

/// The versions of the server that Moonlight takes for its protocol.
const APP_VERSION: &str = "7.1.431.-1";
const GFE_VERSION: &str = "3.23.0.74";

/// The codecs in the server's list of them.
const H264: u32 = 0x1;
const H265: u32 = 0x100;

/// The one entry in the TV's list of what this computer offers.
const APP_ID: &str = "1";

/// Serves TVs until it is dropped.
pub(crate) async fn serve(host: Arc<Host>, http: TcpListener, https: TcpListener) {
    let tls = match tls(&host) {
        Ok(tls) => tls,
        Err(err) => {
            tracing::error!(%err, "the TVs' web server cannot use this computer's certificate");
            return;
        }
    };
    let mut connections = JoinSet::new();
    loop {
        let (accepted, tls) = tokio::select! {
            accepted = http.accept() => (accepted, None),
            accepted = https.accept() => (accepted, Some(tls.clone())),
            Some(_) = connections.join_next() => continue,
        };
        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(err) => {
                // Such as too many open files, which passes.
                tracing::debug!(%err, "accepting a TV's connection failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if !crate::is_local(peer.ip()) || connections.len() >= CONNECTIONS {
            continue;
        }
        let Ok(local) = stream.local_addr() else {
            continue;
        };
        connections.spawn(serve_connection(
            Arc::clone(&host),
            stream,
            local,
            peer,
            tls,
        ));
    }
}

/// Serves a connection, over TLS where `tls` is given.
async fn serve_connection(
    host: Arc<Host>,
    stream: TcpStream,
    local: SocketAddr,
    peer: SocketAddr,
    tls: Option<TlsAcceptor>,
) {
    let Some(tls) = tls else {
        return serve_requests(&host, stream, local, peer, None).await;
    };
    match tokio::time::timeout(REQUEST_TIMEOUT, tls.accept(stream)).await {
        Ok(Ok(stream)) => {
            let (_, connection) = stream.get_ref();
            let certificate = connection
                .peer_certificates()
                .and_then(|chain| chain.first())
                .map(|certificate| certificate.to_vec());
            serve_requests(&host, stream, local, peer, certificate).await;
        }
        Ok(Err(err)) => tracing::debug!(%err, "a TV's TLS handshake failed"),
        Err(_) => tracing::debug!(%peer, "a TV took too long for its TLS handshake"),
    }
}

async fn serve_requests(
    host: &Host,
    stream: impl AsyncRead + AsyncWrite + Unpin,
    local: SocketAddr,
    peer: SocketAddr,
    certificate: Option<Vec<u8>>,
) {
    let service = service_fn(|request: Request<Incoming>| {
        // Asked for each request, as the user may forget the TV meanwhile.
        let paired = certificate
            .as_deref()
            .is_some_and(|certificate| host.is_paired(certificate));
        let caller = Caller {
            local: local.ip(),
            tv: peer.ip(),
            paired,
        };
        async move { Ok::<_, std::convert::Infallible>(answer(host, &caller, request.uri()).await) }
    });
    let served = hyper::server::conn::http1::Builder::new()
        .max_buf_size(16 * 1024)
        .timer(TokioTimer::new())
        .header_read_timeout(REQUEST_TIMEOUT)
        .serve_connection(TokioIo::new(stream), service)
        .await;
    if let Err(err) = served {
        tracing::debug!(%err, "a TV's connection failed");
    }
}

/// Who sent a request.
struct Caller {
    /// The address of this computer the TV reached.
    local: IpAddr,
    tv: IpAddr,
    /// Whether it came with the certificate of a paired TV, which HTTPS made it prove.
    paired: bool,
}

async fn answer(host: &Host, caller: &Caller, uri: &Uri) -> Response<Full<Bytes>> {
    let query = uri.query().unwrap_or_default();
    let parameters: HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    let path = uri.path();
    tracing::debug!(tv = %caller.tv, path, paired = caller.paired, "a TV asks");
    match path {
        "/serverinfo" => server_info(host, caller),
        "/pair" => pair(host, caller, &parameters).await,
        _ if !caller.paired => failure(StatusCode::UNAUTHORIZED, "this TV is not paired"),
        "/applist" => xml(&format!(
            "<App><IsHdrSupported>0</IsHdrSupported><AppTitle>{}</AppTitle><ID>{APP_ID}</ID></App>",
            escape(&host.name)
        )),
        "/launch" | "/resume" => launch(host, caller, path, &parameters),
        "/cancel" => {
            host.stop(Some(caller.tv));
            xml("<cancel>1</cancel>")
        }
        _ => failure(StatusCode::NOT_FOUND, "there is no such page"),
    }
}

fn server_info(host: &Host, caller: &Caller) -> Response<Full<Bytes>> {
    let codecs = match host.codec() {
        Some(Codec::H264) => H264,
        // A TV asks for H.264 too, and drops a host that has none.
        Some(Codec::H265) | None => H264 | H265,
    };
    let fields = [
        ("hostname", escape(&host.name)),
        ("appversion", APP_VERSION.into()),
        ("GfeVersion", GFE_VERSION.into()),
        ("uniqueid", host.id()),
        ("HttpsPort", HTTPS_PORT.to_string()),
        ("ExternalPort", HTTP_PORT.to_string()),
        ("mac", String::new()),
        ("MaxLumaPixelsHEVC", "1869449984".into()),
        ("LocalIP", caller.local.to_string()),
        ("ServerCodecModeSupport", codecs.to_string()),
        ("PairStatus", u8::from(caller.paired).to_string()),
        // A new launch takes the place of a running stream, so none is ever in the way.
        ("currentgame", "0".into()),
        ("state", "SUNSHINE_SERVER_FREE".into()),
    ];
    xml(&fields.map(|(tag, value)| field(tag, &value)).concat())
}

async fn pair(
    host: &Host,
    caller: &Caller,
    parameters: &HashMap<String, String>,
) -> Response<Full<Bytes>> {
    let bytes = |name: &str| hex::decode(parameters.get(name)?).ok();
    let step = if let Some(challenge) = bytes("clientchallenge") {
        host.pairing_step(caller.tv, |pairing, identity| {
            pairing.answer_challenge(identity, &challenge)
        })
        .map(|answer| ("challengeresponse", answer))
    } else if let Some(commitment) = bytes("serverchallengeresp") {
        host.pairing_step(caller.tv, |pairing, identity| {
            pairing.reveal_secret(identity, &commitment)
        })
        .map(|secret| ("pairingsecret", secret))
    } else if let Some(secret) = bytes("clientpairingsecret") {
        return match host.finish_pairing(caller.tv, &secret) {
            Ok(()) => xml("<paired>1</paired>"),
            Err(err) => {
                tracing::info!(tv = %caller.tv, %err, "pairing a TV failed");
                xml("<paired>0</paired>")
            }
        };
    } else {
        match parameters.get("phrase").map(String::as_str) {
            Some("getservercert") => {
                let certificate = bytes("clientcert").and_then(|text| Certificate::from_pem(&text));
                let salt = bytes("salt").and_then(|salt| salt.try_into().ok());
                let (Some(certificate), Some(salt)) = (certificate, salt) else {
                    return failure(StatusCode::BAD_REQUEST, "the TV's certificate is missing");
                };
                let pairing = Pairing::new(certificate, salt);
                let entered = host.wait_for_pin(caller.tv, pairing);
                if tokio::time::timeout(PIN_TIMEOUT, entered).await != Ok(true) {
                    return xml("<paired>0</paired>");
                }
                Ok(("plaincert", host.certificate().pem().into_bytes()))
            }
            // The TV tries out its new certificate.
            Some("pairchallenge") => {
                return xml(if caller.paired {
                    "<paired>1</paired>"
                } else {
                    "<paired>0</paired>"
                });
            }
            _ => return failure(StatusCode::BAD_REQUEST, "this is no step of a pairing"),
        }
    };
    match step {
        Ok((tag, value)) => xml(&[field("paired", "1"), field(tag, &hex::encode(value))].concat()),
        Err(err) => {
            tracing::info!(tv = %caller.tv, %err, "pairing a TV failed");
            xml("<paired>0</paired>")
        }
    }
}

fn launch(
    host: &Host,
    caller: &Caller,
    path: &str,
    parameters: &HashMap<String, String>,
) -> Response<Full<Bytes>> {
    let key = parameters
        .get("rikey")
        .and_then(|key| hex::decode(key).ok()?.try_into().ok());
    let key_id = parameters
        .get("rikeyid")
        .and_then(|id| id.parse::<i32>().ok());
    let (Some(key), Some(key_id)) = (key, key_id) else {
        return failure(StatusCode::BAD_REQUEST, "the stream's key is missing");
    };
    // The lower half is the number of channels.
    let sound = parameters.get("surroundAudioInfo");
    if sound.is_some_and(|sound| sound.parse().is_ok_and(|sound: u32| sound & 0xffff != 2)) {
        let advice = "The sound is stereo only. Choose stereo in Moonlight's settings.";
        return failure(StatusCode::NOT_ACCEPTABLE, advice);
    }
    let (Some(video_ping), Some(audio_ping), Some(connect)) = (ping(), ping(), connect_data())
    else {
        return failure(StatusCode::INTERNAL_SERVER_ERROR, "no random numbers");
    };
    host.launch(Launch {
        tv: caller.tv,
        local: caller.local,
        key,
        key_id: key_id.cast_unsigned(),
        video_ping,
        audio_ping,
        connect,
    });
    let session = format!("rtsp://{}", SocketAddr::new(caller.local, RTSP_PORT));
    let done = if path == "/launch" {
        "gamesession"
    } else {
        "resume"
    };
    xml(&[field("sessionUrl0", &session), field(done, "1")].concat())
}

/// A random payload for the TV to send, in characters a header may have.
fn ping() -> Option<[u8; 16]> {
    let mut half = [0; 8];
    aws_lc_rs::rand::fill(&mut half).ok()?;
    hex::encode_upper(half).into_bytes().try_into().ok()
}

/// A random number to connect with; zero would be that of a TV that knows none.
fn connect_data() -> Option<u32> {
    let mut bytes = [0; 4];
    aws_lc_rs::rand::fill(&mut bytes).ok()?;
    Some(u32::from_be_bytes(bytes).max(1))
}

fn field(tag: &str, value: &str) -> String {
    format!("<{tag}>{value}</{tag}>")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn xml(fields: &str) -> Response<Full<Bytes>> {
    respond(StatusCode::OK, "OK", fields)
}

fn failure(status: StatusCode, message: &str) -> Response<Full<Bytes>> {
    respond(status, message, "")
}

/// The answer to a TV, which reads the status from the XML and always wants HTTP's to be 200.
fn respond(status: StatusCode, message: &str, fields: &str) -> Response<Full<Bytes>> {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><root status_code="{}" status_message="{message}">{fields}</root>"#,
        status.as_u16()
    );
    Response::new(Full::new(body.into()))
}

fn tls(host: &Host) -> Result<TlsAcceptor, rustls::Error> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let certificate = CertificateDer::from(host.certificate().der().to_vec());
    let key = PrivatePkcs8KeyDer::from(host.key_der());
    let config = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(Arc::new(AnyCertificate(provider)))
        .with_single_cert(vec![certificate], key.into())?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Accepts every certificate whose key the TV proves to have.
///
/// A TV signs its own certificate, so there is no authority to check; each request instead
/// checks whether the certificate is that of a paired TV.
#[derive(Debug)]
struct AnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl ClientCertVerifier for AnyCertificate {
    fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _certificate: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, certificate, signature, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;
    use googletest::prelude::*;
    use http_body_util::BodyExt as _;
    use std::net::Ipv4Addr;
    use tokio::sync::mpsc;

    async fn ask(host: &Host, paired: bool, uri: &'static str) -> googletest::Result<String> {
        let caller = Caller {
            local: [192, 168, 1, 10].into(),
            tv: [192, 168, 1, 20].into(),
            paired,
        };
        let answer = answer(host, &caller, &Uri::from_static(uri)).await;
        let body = answer.into_body().collect().await?.to_bytes();
        Ok(String::from_utf8(body.to_vec())?)
    }

    /// A TV that is not paired learns who the computer is, and cannot launch or end a stream,
    /// and one that is forgotten or cancels loses what it launched.
    #[tokio::test]
    async fn only_a_paired_tv_can_launch() -> googletest::Result<()> {
        const LAUNCH: &str = "/launch?rikey=000102030405060708090a0b0c0d0e0f&rikeyid=-5";
        const TV: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20));
        let directory = tempfile::tempdir()?;
        let identity = Identity::open(&directory.path().join("computer.pem"))?;
        let (orders, _received) = mpsc::unbounded_channel();
        let host = Host::new("JetKVM".into(), identity, orders, Arc::new(drop));
        let launched = |host: &Host| host.with_pending(TV, |pending| pending.launch.key_id);

        let info = ask(&host, false, "/serverinfo").await?;
        assert_that!(info, contains_substring("<PairStatus>0</PairStatus>"));
        for uri in ["/applist", "/cancel", LAUNCH] {
            let refused = ask(&host, false, uri).await?;
            assert_that!(refused, contains_substring(r#"status_code="401""#));
        }
        assert_that!(launched(&host), none());

        let answer = ask(&host, true, LAUNCH).await?;
        assert_that!(
            answer,
            contains_substring("<sessionUrl0>rtsp://192.168.1.10:48010</sessionUrl0>")
        );
        assert_that!(launched(&host), some(eq(0xffff_fffb)));
        host.forget_tvs()?;
        assert_that!(launched(&host), none());

        ask(&host, true, LAUNCH).await?;
        host.stop(Some([192, 168, 1, 30].into()));
        assert_that!(launched(&host), some(anything()));
        ask(&host, true, "/cancel").await?;
        assert_that!(launched(&host), none());
        // Without having announced a format, there is nothing to play.
        ask(&host, true, LAUNCH).await?;
        assert_that!(host.play(TV).await, eq(false));
        Ok(())
    }
}
