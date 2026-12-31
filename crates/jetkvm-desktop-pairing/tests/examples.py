"""Makes the examples from ADR 38, ADR 90 and the RFCs they name (9807, 9497, 9496, 9380) alone.

Ed25519 and Argon2id are those of the package `cryptography`, and everything else of OPAQUE is written out here.
Every random number is fixed, so the output is too:

    uv run --no-project --with cryptography python examples.py | diff - examples.json
"""
import base64, hashlib, hmac, json, sys
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives.kdf.argon2 import Argon2id
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

# --- ristretto255, RFC 9496
P = 2**255 - 19
L = 2**252 + 27742317777372353535851937790883648493
D = -121665 * pow(121666, -1, P) % P
I = pow(2, (P - 1) // 4, P)
neg = lambda x: x % P & 1
ab = lambda x: (P - x) % P if neg(x) else x % P

def sqrt_ratio(u, v):
    r = u * pow(v, 3, P) * pow(u * pow(v, 7, P), (P - 5) // 8, P) % P
    c = v * r * r % P
    ok, flip, flip_i = c == u % P, c == -u % P, c == -u * I % P
    if flip or flip_i: r = r * I % P
    return ok or flip, ab(r)

INVSQRT_A_MINUS_D = sqrt_ratio(1, (-1 - D) % P)[1]
SQRT_AD_MINUS_ONE = 25063068953384623474111414158702152701244531502492656460079210482610430750235
ONE_MINUS_D_SQ = (1 - D * D) % P
D_MINUS_ONE_SQ = (D - 1) ** 2 % P

def add(p, q):
    (x1, y1, z1, t1), (x2, y2, z2, t2) = p, q
    a, b = (y1 - x1) * (y2 - x2) % P, (y1 + x1) * (y2 + x2) % P
    c, d = 2 * D * t1 * t2 % P, 2 * z1 * z2 % P
    e, f, g, h = b - a, d - c, d + c, b + a
    return e * f % P, g * h % P, f * g % P, e * h % P

def mul(k, p):
    r = (0, 1, 1, 0)
    while k:
        if k & 1: r = add(r, p)
        p, k = add(p, p), k >> 1
    return r

def encode(p):
    x0, y0, z0, t0 = p
    u1, u2 = (z0 + y0) * (z0 - y0) % P, x0 * y0 % P
    _, inv = sqrt_ratio(1, u1 * u2 * u2 % P)
    d1, d2 = inv * u1 % P, inv * u2 % P
    zi = d1 * d2 * t0 % P
    if neg(t0 * zi): x, y, d = y0 * I % P, x0 * I % P, d1 * INVSQRT_A_MINUS_D % P
    else: x, y, d = x0, y0, d2
    if neg(x * zi): y = -y % P
    return ab(d * (z0 - y)).to_bytes(32, "little")

def elligator(b):
    t = int.from_bytes(b, "little") % 2**255 % P
    r = I * t * t % P
    u = (r + 1) * ONE_MINUS_D_SQ % P
    v = (-1 - r * D) * (r + D) % P
    ok, s = sqrt_ratio(u, v)
    if not ok: s, c = -ab(s * t) % P, r
    else: c = P - 1
    n = (c * (r - 1) * D_MINUS_ONE_SQ - v) % P
    w0, w1, w2, w3 = 2 * s * v, n * SQRT_AD_MINUS_ONE, 1 - s * s, 1 + s * s
    return w0 * w3 % P, w2 * w1 % P, w1 * w3 % P, w0 * w2 % P

BY = 4 * pow(5, -1, P) % P
BX = ab(sqrt_ratio((BY * BY - 1) % P, (D * BY * BY + 1) % P)[1])
B = (BX, BY, 1, BX * BY % P)

# --- RFC 9380 and RFC 9497, ristretto255-SHA512 in the mode OPRF
sha = lambda b: hashlib.sha512(b).digest()
i2 = lambda n: n.to_bytes(2, "big")
CTX = b"OPRFV1-\x00-ristretto255-SHA512"

def xmd(msg, dst, n=64):
    dst += bytes([len(dst)])
    b0 = sha(bytes(128) + msg + i2(n) + b"\0" + dst)
    return sha(b0 + b"\1" + dst)[:n]

def to_group(msg):
    u = xmd(msg, b"HashToGroup-" + CTX)
    return add(elligator(u[:32]), elligator(u[32:]))

def derive_scalar(seed, info):
    u = xmd(seed + i2(len(info)) + info + b"\0", b"DeriveKeyPair" + CTX)
    return int.from_bytes(u, "little") % L

# --- RFC 9807
mac = lambda k, m: hmac.new(k, m, hashlib.sha512).digest()
def expand(prk, info, n):
    out, t, c = b"", b"", 1
    while len(out) < n:
        t = mac(prk, t + info + bytes([c])); out += t; c += 1
    return out[:n]
derive_dh = lambda seed: derive_scalar(seed, b"OPAQUE-DeriveDiffieHellmanKeyPair")
def derive_secret(s, label, h):
    label = b"OPAQUE-" + label
    return expand(s, i2(64) + bytes([len(label)]) + label + bytes([len(h)]) + h, 64)
s32 = lambda k: k.to_bytes(32, "little")

def opaque(code, credential, context_of, stretch=lambda output: output):
    fixed = lambda name: hashlib.sha512(b"example " + name).digest()
    scalar = lambda name: int.from_bytes(fixed(name), "little") % L
    # The registration, which the service makes with itself
    seed, sk = fixed(b"seed"), scalar(b"service key")
    pk = encode(mul(sk, B))
    oprf_key = derive_scalar(expand(seed, credential + b"OprfKey", 32), b"OPAQUE-DeriveKeyPair")
    unblinded = encode(mul(oprf_key, to_group(code)))
    output = sha(i2(len(code)) + code + i2(32) + unblinded + b"Finalize")
    rwd = mac(b"", output + stretch(output))
    nonce = fixed(b"envelope")[:32]
    masking_key = expand(rwd, b"MaskingKey", 64)
    csk = derive_dh(expand(rwd, nonce + b"PrivateKey", 32))
    cpk = encode(mul(csk, B))
    tag = mac(expand(rwd, nonce + b"AuthKey", 64), nonce + pk + i2(32) + pk + i2(32) + cpk)
    envelope = nonce + tag
    # KE1
    blind, ce, cn = scalar(b"blind"), scalar(b"viewer share"), fixed(b"viewer nonce")[:32]
    blinded = mul(blind, to_group(code))
    ke1 = encode(blinded) + cn + encode(mul(ce, B))
    context = context_of(ke1)
    # KE2
    se, sn, mn = scalar(b"service share"), fixed(b"service nonce")[:32], fixed(b"mask")[:32]
    pad = expand(masking_key, mn + b"CredentialResponsePad", 128)
    masked = bytes(a ^ b for a, b in zip(pad, pk + envelope))
    response = encode(mul(oprf_key, blinded)) + mn + masked
    share = encode(mul(se, B))
    preamble = (b"OPAQUEv1-" + i2(len(context)) + context + i2(32) + cpk + ke1 + i2(32) + pk
                + response + sn + share)
    ikm = (encode(mul(se * ce % L, B)) + encode(mul(sk * ce % L, B)) + encode(mul(se * csk % L, B)))
    prk = mac(b"", ikm)
    handshake = derive_secret(prk, b"HandshakeSecret", sha(preamble))
    session = derive_secret(prk, b"SessionKey", sha(preamble))
    server_mac = mac(derive_secret(handshake, b"ServerMAC", b""), sha(preamble))
    ke2 = response + sn + share + server_mac
    # KE3
    ke3 = mac(derive_secret(handshake, b"ClientMAC", b""), sha(preamble + server_mac))
    return ke1, ke2, ke3, context, {
        "setup": b64(seed + s32(sk) + encode(mul(scalar(b"unused"), B))),
        "record": b64(cpk + masking_key + envelope),
        "viewerState": b64(s32(blind) + ke1 + s32(ce) + cn),
        "serviceState": b64(session + ke3),
    }

# --- ADR 38
def key(seed):
    private = Ed25519PrivateKey.from_private_bytes(seed)
    return private, private.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
def E(*parts):
    return b"".join(len(p).to_bytes(8, "big") + p for p in parts)
def text(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False)
b64 = lambda b: base64.b64encode(b).decode()
url = lambda b: base64.urlsafe_b64encode(b).decode().rstrip("=")
public = lambda k: "pair_" + url(k)

vseed, sseed, oseed = bytes(range(32)), bytes(range(32, 64)), bytes(range(64, 96))
(v, V), (s, S), (_, W) = key(vseed), key(sseed), key(oseed)
other = {"name": "tablet", "key": public(W)}

def introduction(first):
    challenge = bytes(range(first, first + 32))
    M = text({"type": "device-metadata", "data": {"deviceVersion": "1.0.0", "source": "guest",
              "key": public(S), "name": "büro \"2\"", "challenge": b64(challenge)}})
    return {"challenge": b64(challenge), "introduction": M}

def connection(first, offered, answered):
    c = introduction(first)
    M, O, A = c["introduction"].encode(), text(offered), text(answered)
    so = v.sign(E(b"os-services-direct/1 offer", M, V, O.encode()))
    sa = s.sign(E(b"os-services-direct/1 answer", M, V, O.encode(), A.encode()))
    return c | {
        "viewerSdp": offered["sdp"], "serviceSdp": answered.get("sdp"),
        "offer": text({"type": "offer", "data": {"key": public(V), "signed": O, "signature": b64(so)}}),
        "answer": text({"type": "answer", "data": {"signed": A, "signature": b64(sa)}}),
    }

def pairing(first, code):
    c = introduction(first)
    pair = lambda data: text({"type": "pair", "data": data})
    ke = lambda m: {"message": b64(m)}
    first_of = lambda ke1: pair({"key": public(V), "name": "Anna's läptop"} | ke(ke1))
    context_of = lambda ke1: E(b"os-services-direct/1 pair", c["introduction"].encode(), first_of(ke1).encode())
    ke1, ke2, ke3, context, states = opaque(code, b"os-services-direct/1", context_of)
    return c | {"code": code.decode(), "name": "Anna's läptop", "context": b64(context),
                "ke1": first_of(ke1), "ke2": pair(ke(ke2)), "ke3": pair(ke(ke3))} | states

# --- ADR 90
def stretch(output):
    return Argon2id(salt=bytes(16), length=64, iterations=3, lanes=4, memory_cost=64 * 1024).derive(output)

def password(first, typed):
    c = introduction(first)
    M = c["introduction"].encode()
    label = b"os-services-direct/1 password"
    offered = lambda ke1: {"sdp": "v=0\r\ns=third\r\n", "password": {"message": b64(ke1)}}
    context_of = lambda ke1: E(label, M, V, sha(text(offered(ke1)).encode()))
    ke1, ke2, ke3, _, states = opaque(typed.encode(), label, context_of, stretch)
    H = sha(text(offered(ke1)).encode())
    message = lambda data: text({"type": "password", "data": data})
    registration = base64.b64decode(states.pop("setup")) + base64.b64decode(states.pop("record"))
    return connection(first, offered(ke1), {"sdp": "v=0\r\ns=answer\r\n"}) | {
        "password": typed, "registration": b64(registration), "ke1": b64(ke1),
        "ke2": message({"message": b64(ke2), "signature": b64(s.sign(E(label, M, V, H, ke2)))}),
        "ke3": message({"message": b64(ke3)}),
        "retryAfter": connection(first, offered(ke1), {"retryAfter": 5})["answer"],
    } | states

json.dump({
    "viewer": "private_pair_" + url(vseed), "viewerPublic": public(V),
    "service": "private_pair_" + url(sseed), "servicePublic": public(S),
    "other": other, "version": "1.0.0", "name": "büro \"2\"",
    "pairing": pairing(100, b"00427183"),
    "occupied": connection(140, {"sdp": "v=0\r\ns=\"first\"\r\n"}, {"occupied": other}),
    "takeOver": connection(180, {"sdp": "v=0\r\ns=second\r\n", "takeOver": public(W)},
                           {"sdp": "v=0\r\ns=answer ü\r\n"}),
    "passwordRequired": connection(20, {"sdp": "v=0\r\ns=third\r\n", "password": {}}, {"passwordRequired": True}),
    "password": password(60, "öffne dich"),
}, sys.stdout, indent=2, ensure_ascii=False)
print()
