//! The tokio runtime over real sockets on loopback: TLS registrar certificates are
//! verified (an rcgen test CA; there is no "insecure" option to turn off), and UDP and
//! TCP carry a registration and a call.

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use aria_sip::framing::{Frame, StreamFramer};
use aria_sip::runtime::{SipHandle, SipRuntime, TlsConfig, TrustRoots};
use aria_sip::testing::{ANSWER, OFFER, account, contact_user, header, invite_to, reply};
use aria_sip::{
    Command, Limits, Listener, RegFailure, SipEvent, SipStack, StackConfig, Transport, Uri,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;

type Res<T> = Result<T, Box<dyn Error>>;

struct Ca {
    cert: rcgen::Certificate,
    issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
}

fn ca(name: &str) -> Res<Ca> {
    let key = rcgen::KeyPair::generate()?;
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())?;
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    let cert = params.self_signed(&key)?;
    let issuer = rcgen::Issuer::new(params, key);
    Ok(Ca { cert, issuer })
}

fn leaf(ca: &Ca, names: &[&str]) -> Res<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
    let key = rcgen::KeyPair::generate()?;
    let names: Vec<String> = names.iter().map(|s| (*s).to_owned()).collect();
    let cert = rcgen::CertificateParams::new(names)?.signed_by(&key, &ca.issuer)?;
    Ok((
        vec![cert.der().clone()],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
    ))
}

/// Serves one TLS connection: answers every REGISTER with 200 and reports each
/// message it saw.
async fn serve_tls(
    acceptor: tokio_rustls::TlsAcceptor,
    sock: tokio::net::TcpStream,
    seen: mpsc::UnboundedSender<String>,
) {
    let Ok(mut tls) = acceptor.accept(sock).await else {
        return;
    };
    let mut framer = StreamFramer::new(Limits::default().max_stream_message);
    let mut buf = vec![0u8; 8192];
    loop {
        let Ok(n) = tls.read(&mut buf).await else {
            return;
        };
        if n == 0 {
            return;
        }
        let Ok(ready) = framer.push(&buf[..n]) else {
            return;
        };
        for f in ready {
            if let Frame::Message(m) = f {
                let text = String::from_utf8_lossy(&m).into_owned();
                let _ = seen.send(text.clone());
                if text.starts_with("REGISTER ") {
                    let ok = reply(&text, 200, "OK", &[("Expires", "600")], "");
                    let _ = tls.write_all(&aria_sip::testing::wire(&ok)).await;
                }
            }
        }
    }
}

/// A TLS "registrar" that answers every REGISTER with 200 and reports what it saw.
async fn tls_registrar(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Res<(SocketAddr, mpsc::UnboundedReceiver<String>)> {
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(chain, key)?;
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (seen, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(serve_tls(acceptor.clone(), sock, seen.clone()));
        }
    });
    Ok((addr, rx))
}

fn stack_on_loopback() -> SipStack {
    let any = |t| Listener {
        transport: t,
        addr: aria_sip::testing::sock("127.0.0.1:0"),
    };
    let local = vec![
        any(Transport::Udp),
        any(Transport::Tcp),
        any(Transport::Tls),
    ];
    SipStack::new(StackConfig::new("Regular/test", local), [9; 32])
}

async fn next_event(rx: &mut mpsc::Receiver<SipEvent>) -> Option<SipEvent> {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .ok()
        .flatten()
}

async fn start(tls: TlsConfig) -> Res<(mpsc::Receiver<SipEvent>, SipHandle)> {
    let (runtime, events, handle) = SipRuntime::bind(stack_on_loopback(), tls).await?;
    tokio::spawn(runtime.run());
    Ok((events, handle))
}

fn tls_account(registrar: SocketAddr, name: &str) -> Res<aria_sip::AccountConfig> {
    let mut acct = account("1099");
    acct.registrar = Uri::parse(&format!("sips:{name}:{}", registrar.port()))?;
    acct.transport = Transport::Tls;
    acct.next_hop = Some(registrar);
    acct.server_name = Some(name.to_owned());
    Ok(acct)
}

#[tokio::test]
async fn tls_registrar_certificate_is_verified_and_bad_cert_fails() {
    let trusted = ca("Regular test CA").expect("ca");
    let (chain, key) = leaf(&trusted, &["registrar.test"]).expect("leaf");
    let (registrar, mut seen) = tls_registrar(chain, key).await.expect("registrar");
    let roots = TlsConfig::with_roots(vec![trusted.cert.der().clone()]).expect("roots");
    let (mut events, handle) = start(roots).await.expect("start");

    // Good certificate, right name: registered.
    let acct = handle
        .add_account(tls_account(registrar, "registrar.test").expect("acct"))
        .await
        .expect("add");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::Registered {
            account: acct,
            expires: 600
        })
    );
    let reg = seen.recv().await.expect("the registrar saw a REGISTER");
    assert!(reg.starts_with("REGISTER sips:registrar.test:"));

    // Right CA, wrong name (and not over the first account's verified connection).
    let acct = handle
        .add_account(tls_account(registrar, "other.test").expect("acct"))
        .await
        .expect("add");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::RegistrationFailed {
            account: acct,
            reason: RegFailure::Transport
        })
    );

    // A certificate from a CA the agent does not trust.
    let rogue = ca("Rogue CA").expect("ca");
    let (chain, key) = leaf(&rogue, &["registrar.test"]).expect("leaf");
    let (rogue_registrar, mut rogue_seen) = tls_registrar(chain, key).await.expect("registrar");
    let acct = handle
        .add_account(tls_account(rogue_registrar, "registrar.test").expect("acct"))
        .await
        .expect("add");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::RegistrationFailed {
            account: acct,
            reason: RegFailure::Transport
        })
    );
    assert!(
        rogue_seen.try_recv().is_err(),
        "nothing was sent to the impostor"
    );
}

#[tokio::test]
async fn tls_default_roots_refuse_a_private_ca() {
    let private = ca("Private CA").expect("ca");
    let (chain, key) = leaf(&private, &["registrar.test"]).expect("leaf");
    let (registrar, _) = tls_registrar(chain, key).await.expect("registrar");
    let (mut events, handle) = start(TlsConfig::webpki()).await.expect("start");
    let acct = handle
        .add_account(tls_account(registrar, "registrar.test").expect("acct"))
        .await
        .expect("add");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::RegistrationFailed {
            account: acct,
            reason: RegFailure::Transport
        })
    );
}

#[tokio::test]
async fn udp_runtime_registers_and_answers_a_call() {
    let pbx = UdpSocket::bind("127.0.0.1:0").await.expect("pbx");
    let pbx_addr = pbx.local_addr().expect("addr");
    let (mut events, handle) = start(TlsConfig::webpki()).await.expect("start");
    let mut acct = account("1099");
    acct.registrar = Uri::parse(&format!("sip:127.0.0.1:{}", pbx_addr.port())).expect("uri");
    acct.next_hop = None;
    let id = handle.add_account(acct).await.expect("add");
    let mut buf = vec![0u8; 65_536];
    let (n, agent) = tokio::time::timeout(Duration::from_secs(5), pbx.recv_from(&mut buf))
        .await
        .expect("REGISTER arrives")
        .expect("recv");
    let register = String::from_utf8_lossy(&buf[..n]).into_owned();
    assert!(register.starts_with("REGISTER sip:127.0.0.1:"));
    let ok = aria_sip::testing::wire(&reply(&register, 200, "OK", &[("Expires", "600")], ""));
    pbx.send_to(&ok, agent).await.expect("send");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::Registered {
            account: id,
            expires: 600
        })
    );

    let user = contact_user(&register).expect("contact user");
    let inv = invite_to(&user, "", OFFER).replace("203.0.113.5", "127.0.0.1");
    pbx.send_to(&aria_sip::testing::wire(&inv), agent)
        .await
        .expect("invite");
    let mut call = None;
    for _ in 0..4 {
        if let Some(SipEvent::Incoming { call: c, .. }) = next_event(&mut events).await {
            call = Some(c);
            break;
        }
    }
    let call = call.expect("an Incoming event");
    handle
        .command(Command::Answer {
            call,
            sdp: ANSWER.to_owned(),
        })
        .await
        .expect("answer");
    let mut got_ok = false;
    for _ in 0..4 {
        let (n, _) = tokio::time::timeout(Duration::from_secs(5), pbx.recv_from(&mut buf))
            .await
            .expect("a response")
            .expect("recv");
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        if text.starts_with("SIP/2.0 200 OK") {
            assert!(header(&text, "Content-Type").is_some());
            got_ok = true;
            break;
        }
    }
    assert!(got_ok);
}

#[tokio::test]
async fn tcp_runtime_registers_over_a_stream() {
    let pbx = TcpListener::bind("127.0.0.1:0").await.expect("pbx");
    let pbx_addr = pbx.local_addr().expect("addr");
    let (mut events, handle) = start(TlsConfig::webpki()).await.expect("start");
    let mut acct = account("1099");
    acct.registrar =
        Uri::parse(&format!("sip:127.0.0.1:{};transport=tcp", pbx_addr.port())).expect("uri");
    acct.transport = Transport::Tcp;
    acct.next_hop = Some(pbx_addr);
    let id = handle.add_account(acct).await.expect("add");
    let (mut sock, _) = tokio::time::timeout(Duration::from_secs(5), pbx.accept())
        .await
        .expect("connects")
        .expect("accept");
    let mut framer = StreamFramer::new(Limits::default().max_stream_message);
    let mut buf = vec![0u8; 8192];
    let mut register = None;
    while register.is_none() {
        let n = sock.read(&mut buf).await.expect("read");
        assert!(n > 0, "closed early");
        register = framer
            .push(&buf[..n])
            .expect("framed")
            .into_iter()
            .find_map(|f| match f {
                Frame::Message(m) => Some(String::from_utf8_lossy(&m).into_owned()),
                _ => None,
            });
    }
    let register = register.expect("a REGISTER");
    assert!(header(&register, "Via").is_some_and(|v| v.starts_with("SIP/2.0/TCP ")));
    let ok = aria_sip::testing::wire(&reply(&register, 200, "OK", &[("Expires", "600")], ""));
    sock.write_all(&ok).await.expect("write");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::Registered {
            account: id,
            expires: 600
        })
    );
    handle.drain().await;
}

#[test]
fn a_trust_store_that_is_empty_or_drops_a_certificate_is_refused() {
    // An empty store would make every registrar fail; a dropped root would leave the
    // configured PBX untrusted. Either is a configuration error, not a warning.
    assert!(TlsConfig::with_roots(Vec::new()).is_err());
    let good = ca("Regular test CA").expect("ca").cert.der().clone();
    let junk = CertificateDer::from(vec![0x30, 0x03, 0x02, 0x01, 0x00]);
    assert!(TlsConfig::with_roots(vec![good.clone(), junk]).is_err());
    assert!(TlsConfig::with_roots(vec![good]).is_ok());
}

/// ★ A private CA is one account's trust, not the process's: an account on the same
/// runtime with no roots of its own keeps the runtime's (here a stand-in for the
/// Mozilla roots), and the private roots trust nothing but their own CA.
#[tokio::test]
async fn a_private_ca_is_trusted_for_its_own_account_only() {
    let public = ca("Public stand-in CA").expect("ca");
    let private = ca("Venue private CA").expect("ca");
    let (chain, key) = leaf(&public, &["public.test", "public2.test"]).expect("leaf");
    let (public_registrar, _) = tls_registrar(chain, key).await.expect("registrar");
    let (chain, key) = leaf(&private, &["private.test"]).expect("leaf");
    let (private_registrar, _) = tls_registrar(chain, key).await.expect("registrar");
    let runtime_roots = TlsConfig::with_roots(vec![public.cert.der().clone()]).expect("roots");
    let (mut events, handle) = start(runtime_roots).await.expect("start");
    let private_roots = TrustRoots::new(vec![private.cert.der().clone()]).expect("roots");

    let mut acct = tls_account(private_registrar, "private.test").expect("acct");
    acct.tls_roots = Some(private_roots.clone());
    let a = handle.add_account(acct).await.expect("add");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::Registered {
            account: a,
            expires: 600
        })
    );
    let b = handle
        .add_account(tls_account(public_registrar, "public.test").expect("acct"))
        .await
        .expect("add");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::Registered {
            account: b,
            expires: 600
        })
    );

    // Fail closed: the private roots don't vouch for anyone else's certificate.
    let mut acct = tls_account(public_registrar, "public2.test").expect("acct");
    acct.tls_roots = Some(private_roots);
    let c = handle.add_account(acct).await.expect("add");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::RegistrationFailed {
            account: c,
            reason: RegFailure::Transport
        })
    );

    // Two accounts on one next hop share its connection: they must trust it alike.
    let err = handle
        .add_account(tls_account(private_registrar, "private.test").expect("acct"))
        .await;
    assert!(matches!(err, Err(aria_sip::SipError::Tls(_))), "{err:?}");
    handle.drain().await;
}

/// L2: when the last account trusting a next hop with its own roots goes, so does the
/// connection those roots verified: a later account with other roots never rides it.
#[tokio::test]
async fn a_connection_verified_with_removed_roots_is_not_reused() {
    let private = ca("Venue private CA").expect("ca");
    let (chain, key) = leaf(&private, &["private.test"]).expect("leaf");
    let (registrar, _) = tls_registrar(chain, key).await.expect("registrar");
    let (mut events, handle) = start(TlsConfig::webpki()).await.expect("start");
    let mut acct = tls_account(registrar, "private.test").expect("acct");
    acct.tls_roots = Some(TrustRoots::new(vec![private.cert.der().clone()]).expect("roots"));
    let a = handle.add_account(acct).await.expect("add");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::Registered {
            account: a,
            expires: 600
        })
    );
    handle.remove_account(a).await.expect("remove");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::Unregistered { account: a })
    );
    // The Mozilla roots don't trust the private CA: a fresh connection fails.
    let b = handle
        .add_account(tls_account(registrar, "private.test").expect("acct"))
        .await
        .expect("add");
    assert_eq!(
        next_event(&mut events).await,
        Some(SipEvent::RegistrationFailed {
            account: b,
            reason: RegFailure::Transport
        })
    );
}
