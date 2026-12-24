//! The web server through which a TV finds out about this computer, pairs with it, and
//! launches the stream.
//!
//! Plain HTTP only tells who the computer is and carries the pairing, which protects itself.
//! Everything else needs HTTPS with the certificate of a paired TV.
//!
//! A connection serves one request, and an address gets only a few connections at a time, so no
//! machine can keep the others from being served.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode, Uri};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, UnixTime};
use tokio_rustls::rustls::server::danger::{ClientCertVerified, ClientCertVerifier};

use crate::moonlight::host::{Host, Launch};
use crate::moonlight::identity::{Certificate, Identity};
use crate::moonlight::{HTTP_PORT, HTTPS_PORT, RTSP_PORT};
use crate::{Codec, PIN_TIMEOUT};

/// How many connections are served at once, over both ports, and how many of them from one
/// address.
const CONNECTIONS: usize = 16;
const CONNECTIONS_OF_ONE: usize = 4;
/// How long a TV may take for its request, and for the start of TLS before it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The versions of the server that Moonlight takes for its protocol.
const APP_VERSION: &str = "7.1.431.-1";
const GFE_VERSION: &str = "3.23.0.74";

/// The codecs in the server's list of them.
const H264: u32 = 0x1;
const H265: u32 = 0x100;

/// The one entry in the TV's list of what this computer offers.
const APP_ID: &str = "1";

/// Takes one of `places` for a connection from `peer`, which is free again once it is dropped,
/// unless that address or all of them together have as many as they may.
///
/// The places are those of each address that has some.
fn take_place(
    places: &mut HashMap<IpAddr, Arc<Semaphore>>,
    peer: IpAddr,
) -> Option<OwnedSemaphorePermit> {
    let taken = |of_one: &Arc<Semaphore>| CONNECTIONS_OF_ONE - of_one.available_permits();
    places.retain(|_, of_one| taken(of_one) > 0);
    if places.values().map(taken).sum::<usize>() >= CONNECTIONS {
        return None;
    }
    let of_peer = places.entry(peer);
    let of_peer = of_peer.or_insert_with(|| Arc::new(Semaphore::new(CONNECTIONS_OF_ONE)));
    Arc::clone(of_peer).try_acquire_owned().ok()
}

/// Serves TVs until it is dropped, which ends every connection.
pub(crate) async fn serve(
    host: &Host<'_>,
    http: &TcpListener,
    https: &TcpListener,
    tls: TlsAcceptor,
) -> Infallible {
    let mut places = HashMap::new();
    let mut connections = FuturesUnordered::new();
    loop {
        let (accepted, tls) = tokio::select! {
            accepted = http.accept() => (accepted, None),
            accepted = https.accept() => (accepted, Some(tls.clone())),
            Some(()) = connections.next() => continue,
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
        if !crate::moonlight::is_local(peer.ip()) {
            continue;
        }
        let place = take_place(&mut places, peer.ip());
        let (Ok(local), Some(place)) = (stream.local_addr(), place) else {
            continue;
        };
        connections.push(async move {
            // The place is taken for as long as the connection is served.
            let _place = place;
            serve_connection(host, stream, local, peer, tls).await;
        });
    }
}

/// Serves a connection, over TLS where `tls` is given.
async fn serve_connection(
    host: &Host<'_>,
    stream: TcpStream,
    local: SocketAddr,
    peer: SocketAddr,
    tls: Option<TlsAcceptor>,
) {
    let Some(tls) = tls else {
        return serve_request(host, stream, local, peer, None).await;
    };
    match tokio::time::timeout(REQUEST_TIMEOUT, tls.accept(stream)).await {
        Ok(Ok(stream)) => {
            let (_, connection) = stream.get_ref();
            let certificate = connection
                .peer_certificates()
                .and_then(|chain| chain.first())
                .map(|certificate| certificate.to_vec());
            serve_request(host, stream, local, peer, certificate).await;
        }
        Ok(Err(err)) => tracing::debug!(%err, "a TV's TLS handshake failed"),
        Err(_) => tracing::debug!(%peer, "a TV took too long for its TLS handshake"),
    }
}

/// Answers the one request of a connection.
async fn serve_request(
    host: &Host<'_>,
    stream: impl AsyncRead + AsyncWrite + Unpin,
    local: SocketAddr,
    peer: SocketAddr,
    certificate: Option<Vec<u8>>,
) {
    let caller = Caller {
        local: local.ip(),
        tv: peer.ip(),
        certificate,
    };
    let service = service_fn(|request: Request<Incoming>| {
        let caller = &caller;
        async move { Ok::<_, Infallible>(answer(host, caller, request.uri()).await) }
    });
    let served = hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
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
    /// The certificate it came with, whose key HTTPS made it prove to have.
    certificate: Option<Vec<u8>>,
}

async fn answer(host: &Host<'_>, caller: &Caller, uri: &Uri) -> Response<Full<Bytes>> {
    let query = uri.query().unwrap_or_default();
    let parameters: HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    let path = uri.path();
    let certificate = caller.certificate.as_deref();
    let paired = certificate.is_some_and(|certificate| host.is_paired(certificate));
    tracing::debug!(tv = %caller.tv, path, paired, "a TV asks");
    match path {
        "/serverinfo" => server_info(host, caller, paired),
        "/pair" => pair(host, caller, paired, &parameters).await,
        _ if !paired => failure(StatusCode::UNAUTHORIZED, "this TV is not paired"),
        "/applist" => xml(&format!(
            "<App><IsHdrSupported>0</IsHdrSupported><AppTitle>{}</AppTitle><ID>{APP_ID}</ID></App>",
            escape(host.name)
        )),
        "/launch" => launch(host, caller, &parameters),
        // Nothing runs here beyond a stream, which ends when its TV leaves it.
        "/cancel" => xml("<cancel>1</cancel>"),
        _ => failure(StatusCode::NOT_FOUND, "there is no such page"),
    }
}

fn server_info(host: &Host<'_>, caller: &Caller, paired: bool) -> Response<Full<Bytes>> {
    let codecs = match host.codec() {
        Some(Codec::H264) => H264,
        // A TV asks for H.264 too, and drops a host that has none.
        Some(Codec::H265) | None => H264 | H265,
    };
    let fields = [
        ("hostname", escape(host.name)),
        ("appversion", APP_VERSION.into()),
        ("GfeVersion", GFE_VERSION.into()),
        ("uniqueid", host.id()),
        ("HttpsPort", HTTPS_PORT.to_string()),
        ("ExternalPort", HTTP_PORT.to_string()),
        ("mac", String::new()),
        ("MaxLumaPixelsHEVC", "1869449984".into()),
        ("LocalIP", caller.local.to_string()),
        ("ServerCodecModeSupport", codecs.to_string()),
        ("PairStatus", u8::from(paired).to_string()),
        // A new launch takes the place of a running stream, so none is ever in the way.
        ("currentgame", "0".into()),
        ("state", "SUNSHINE_SERVER_FREE".into()),
    ];
    xml(&fields.map(|(tag, value)| field(tag, &value)).concat())
}

async fn pair(
    host: &Host<'_>,
    caller: &Caller,
    paired: bool,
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
                let entered = host.start_pairing(caller.tv, certificate, salt);
                if tokio::time::timeout(PIN_TIMEOUT, entered).await != Ok(true) {
                    return xml("<paired>0</paired>");
                }
                Ok(("plaincert", host.certificate().pem().into_bytes()))
            }
            // The TV tries out its new certificate.
            Some("pairchallenge") => {
                return xml(if paired {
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
    host: &Host<'_>,
    caller: &Caller,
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
    xml(&[field("sessionUrl0", &session), field("gamesession", "1")].concat())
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

pub(crate) fn tls(identity: &Identity) -> Result<TlsAcceptor, rustls::Error> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let certificate = CertificateDer::from(identity.certificate().der().to_vec());
    let key = PrivatePkcs8KeyDer::from(identity.key_der().to_vec());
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
    use crate::Event;
    use crate::moonlight::identity::Identity;
    use crate::report::Report;
    use googletest::prelude::*;
    use http_body_util::BodyExt as _;
    use std::cell::Cell;
    use std::net::Ipv4Addr;
    use tokio::sync::watch;

    const TV: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20));

    async fn ask(
        host: &Host<'_>,
        certificate: Option<&Certificate>,
        uri: &str,
    ) -> googletest::Result<String> {
        let caller = Caller {
            local: [192, 168, 1, 10].into(),
            tv: TV,
            certificate: certificate.map(|certificate| certificate.der().to_vec()),
        };
        let answer = answer(host, &caller, &uri.parse()?).await;
        let body = answer.into_body().collect().await?.to_bytes();
        Ok(String::from_utf8(body.to_vec())?)
    }

    /// A TV learns who the computer is without being paired, and can launch a stream only with
    /// the certificate it paired with.
    #[tokio::test]
    async fn only_a_paired_tv_can_launch() -> googletest::Result<()> {
        const LAUNCH: &str = "/launch?rikey=000102030405060708090a0b0c0d0e0f&rikeyid=-5";
        let directory = tempfile::tempdir()?;
        let mut identity = Identity::open(&directory.path().join("computer.pem"))?;
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        let other = Identity::open(&directory.path().join("other.pem"))?;
        let (tv, other) = (tv.certificate(), other.certificate());
        identity.pair(tv.clone())?;
        let report = Report::new(&drop);
        let codec = watch::Sender::new(None);
        let host = Host::new("JetKVM", identity, codec.subscribe(), &report);
        let launched = || host.with_pending(TV, |pending, _| pending.launch.key_id);

        let info = ask(&host, None, "/serverinfo").await?;
        assert_that!(info, contains_substring("<PairStatus>0</PairStatus>"));
        let info = ask(&host, Some(tv), "/serverinfo").await?;
        assert_that!(info, contains_substring("<PairStatus>1</PairStatus>"));
        for stranger in [None, Some(other)] {
            for uri in ["/applist", "/cancel", LAUNCH] {
                let refused = ask(&host, stranger, uri).await?;
                assert_that!(refused, contains_substring(r#"status_code="401""#));
            }
        }
        assert_that!(launched(), none());

        let answer = ask(&host, Some(tv), LAUNCH).await?;
        assert_that!(
            answer,
            contains_substring("<sessionUrl0>rtsp://192.168.1.10:48010</sessionUrl0>")
        );
        assert_that!(launched(), some(eq(0xffff_fffb)));
        // Nothing runs here that a TV could cancel, and what it launched is not that.
        let answer = ask(&host, Some(tv), "/cancel").await?;
        assert_that!(answer, contains_substring("<cancel>1</cancel>"));
        assert_that!(launched(), some(anything()));
        Ok(())
    }

    /// Each step of a pairing is taken once and in order: a repeated one ends the pairing, and
    /// nothing after it is answered.
    #[tokio::test]
    async fn a_repeated_step_ends_the_pairing() -> googletest::Result<()> {
        const PAIRED: &str = "<paired>1</paired>";
        const REFUSED: &str = "<paired>0</paired>";
        let directory = tempfile::tempdir()?;
        let identity = Identity::open(&directory.path().join("computer.pem"))?;
        let tv = Identity::open(&directory.path().join("tv.pem"))?;
        let asked = Cell::new(None);
        let events = |event| {
            if let Event::On(status) = event {
                asked.set(status.pairing);
            }
        };
        let report = Report::new(&events);
        let codec = watch::Sender::new(None);
        let host = Host::new("JetKVM", identity, codec.subscribe(), &report);

        let certificate = hex::encode(tv.certificate().pem());
        let salt = hex::encode([7; 16]);
        let request = format!("/pair?phrase=getservercert&clientcert={certificate}&salt={salt}");
        let begin = ask(&host, None, &request);
        let enter = async {
            asked
                .get()
                .map(|request| report.enter_pin(request, "1234".into()))
        };
        let (answered, entered) = tokio::join!(begin, enter);
        assert_that!(entered, some(eq(())));
        assert_that!(answered?, contains_substring(PAIRED));

        // Neither step has to prove anything yet, so only its place decides whether it is taken.
        let challenge = format!("/pair?clientchallenge={}", hex::encode([1; 16]));
        let commitment = format!("/pair?serverchallengeresp={}", hex::encode([2; 32]));
        assert_that!(
            ask(&host, None, &challenge).await?,
            contains_substring(PAIRED)
        );
        assert_that!(
            ask(&host, None, &commitment).await?,
            contains_substring(PAIRED)
        );
        assert_that!(
            ask(&host, None, &commitment).await?,
            contains_substring(REFUSED)
        );
        assert_that!(
            ask(&host, None, &challenge).await?,
            contains_substring(REFUSED)
        );
        Ok(())
    }

    /// A machine that opens one connection after the other gets a few places, and leaves the
    /// others to the TVs.
    #[test]
    fn no_address_takes_every_place() {
        let mut places = HashMap::new();
        let machine = [192, 168, 1, 66].into();
        {
            let held: Vec<_> = (0..CONNECTIONS)
                .filter_map(|_| take_place(&mut places, machine))
                .collect();
            assert_that!(held, len(eq(CONNECTIONS_OF_ONE)));
            assert_that!(take_place(&mut places, TV), some(anything()));
        }
        // A place is free again once its connection has ended.
        assert_that!(take_place(&mut places, machine), some(anything()));
        // All addresses together get no more than there are.
        let held: Vec<_> = (0..=u8::MAX)
            .filter_map(|last| take_place(&mut places, [192, 168, 2, last].into()))
            .collect();
        assert_that!(held, len(eq(CONNECTIONS)));
    }
}
