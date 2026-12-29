//! A phone at the door, over the real network of this Mac.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agentdeck_remote::{Config, Event, Server};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{self, ClientConfig, DigitallySignedStruct, SignatureScheme};

/// The phone's rule: this certificate, and nothing else about it.
#[derive(Debug)]
struct Pinned(String);

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(&self, cert: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        let seen: String = ring::digest::digest(&ring::digest::SHA256, cert).as_ref().iter().map(|b| format!("{b:02x}")).collect();
        if seen == self.0 { Ok(ServerCertVerified::assertion()) } else { Err(rustls::Error::General("another certificate".into())) }
    }
    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("too old".into()))
    }
    #[allow(deprecated)]
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &rustls::crypto::ring::default_provider().signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

struct Phone(BufReader<TlsStream<TcpStream>>);

impl Phone {
    async fn call(port: u16, fingerprint: &str) -> Option<Self> {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned(fingerprint.into())))
            .with_no_client_auth();
        let socket = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let name = ServerName::try_from("agentdeck").unwrap();
        Some(Self(BufReader::new(TlsConnector::from(Arc::new(config)).connect(name, socket).await.ok()?)))
    }

    async fn say(&mut self, message: Value) {
        self.0.write_all(format!("{message}\n").as_bytes()).await.unwrap();
        self.0.flush().await.unwrap();
    }

    /// `None` once the Mac has hung up.
    async fn hear(&mut self) -> Option<Value> {
        let mut line = String::new();
        let read = timeout(Duration::from_secs(5), self.0.read_line(&mut line)).await.expect("no answer");
        read.ok().filter(|n| *n > 0).map(|_| serde_json::from_str(&line).unwrap())
    }

    async fn ask(port: u16, fingerprint: &str, hello: Value) -> (Self, Value) {
        let mut phone = Self::call(port, fingerprint).await.unwrap();
        phone.say(hello).await;
        let answer = phone.hear().await.unwrap();
        (phone, answer)
    }
}

struct Mac {
    dir: PathBuf,
    server: Server,
    events: UnboundedReceiver<Event>,
}

impl Mac {
    fn open(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("agentdeck-door-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (server, events) = Server::start(Config { dir: dir.clone(), port: 0, name: "Mac".into() }).unwrap();
        Self { dir, server, events }
    }

    async fn next(&mut self) -> Event {
        timeout(Duration::from_secs(5), self.events.recv()).await.expect("nothing happened").unwrap()
    }

    /// A phone let in: its key, and the fingerprint it knows.
    async fn pair(&mut self) -> (Phone, String, String) {
        let link = self.server.offer().unwrap().link;
        let (code, print) = (part(&link, "c"), part(&link, "f"));
        let (phone, answer) = Phone::ask(self.server.port(), &print, json!({"pair": code, "name": "Mon\niPhone"})).await;
        assert_eq!(answer["mac"], "Mac");
        (phone, answer["key"].as_str().unwrap().to_string(), print)
    }
}

impl Drop for Mac {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn part(link: &str, name: &str) -> String {
    let query = link.split_once('?').unwrap().1;
    query.split('&').find_map(|p| p.strip_prefix(&format!("{name}="))).unwrap().to_string()
}

#[tokio::test]
async fn a_phone_pairs_once_then_comes_back_with_its_key() {
    let mut mac = Mac::open("pair");
    let link = mac.server.offer().unwrap().link;
    assert_eq!(part(&link, "p"), mac.server.port().to_string());
    let (mut phone, key, print) = mac.pair().await;
    assert!(matches!(mac.next().await, Event::Devices));
    let Event::Joined { client, out, .. } = mac.next().await else { panic!("not in") };
    phone.say(json!({"ping": 1})).await;
    phone.say(json!({"op": "open"})).await;
    let Event::Said { client: from, message } = mac.next().await else { panic!("not heard") };
    assert_eq!((from, message["op"].as_str()), (client, Some("open")));
    out.send(json!({"hello": "é"}).to_string()).await.unwrap();
    assert_eq!(phone.hear().await.unwrap()["hello"], "é");
    drop(phone);
    assert!(matches!(mac.next().await, Event::Left { client: gone } if gone == client));
    assert_eq!(mac.server.devices()[0].name, "MoniPhone");

    // The codes are spent, the older one too.
    for code in [part(&link, "c"), String::new(), key.clone()] {
        let (mut stranger, answer) = Phone::ask(mac.server.port(), &print, json!({"pair": code})).await;
        assert_eq!((answer["refused"].as_str(), stranger.hear().await), (Some("code"), None));
    }
    let (_phone, answer) = Phone::ask(mac.server.port(), &print, json!({"key": key})).await;
    assert_eq!(answer["mac"], "Mac");
    // The key is nowhere on this disk, and nobody else reads the rest.
    use std::os::unix::fs::PermissionsExt as _;
    for file in std::fs::read_dir(&mac.dir).unwrap().flatten() {
        assert!(!String::from_utf8_lossy(&std::fs::read(file.path()).unwrap()).contains(&key));
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[tokio::test]
async fn strangers_stay_out() {
    let mac = Mac::open("strangers");
    let print = part(&mac.server.offer().unwrap().link, "f");
    mac.server.withdraw_offer();
    assert!(Phone::call(mac.server.port(), &"0".repeat(64)).await.is_none(), "another Mac was trusted");
    for hello in [json!({"key": "nope"}), json!({"key": "nope", "tunnel": 22}), json!({}), json!([1]), json!({"key": ""})] {
        let (mut phone, answer) = Phone::ask(mac.server.port(), &print, hello).await;
        assert_eq!((answer["refused"].as_str(), phone.hear().await), (Some("key"), None));
    }
    let mut endless = Phone::call(mac.server.port(), &print).await.unwrap();
    let _ = endless.0.write_all(&[b'a'; 9000]).await;
    let _ = endless.0.flush().await;
    let mut rest = Vec::new();
    let _ = timeout(Duration::from_secs(5), endless.0.read_to_end(&mut rest)).await.expect("still listening");
    assert!(rest.is_empty());
}

#[tokio::test]
async fn a_removed_phone_is_cut_off() {
    let mut mac = Mac::open("removed");
    let (mut phone, key, print) = mac.pair().await;
    let id = mac.server.devices()[0].id.clone();
    let page = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = page.local_addr().unwrap().port();
    mac.server.allow_ports(HashSet::from([port]));
    let (mut tunnel, _) = Phone::ask(mac.server.port(), &print, json!({"key": key, "tunnel": port})).await;
    mac.server.revoke(&id).unwrap();
    assert_eq!((phone.hear().await, tunnel.hear().await), (None, None));
    let (_, answer) = Phone::ask(mac.server.port(), &print, json!({"key": key})).await;
    assert_eq!(answer["refused"], "key");
}

#[tokio::test]
async fn a_tunnel_only_goes_where_it_may() {
    let mut mac = Mac::open("tunnel");
    let (_phone, key, print) = mac.pair().await;
    let page = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = page.local_addr().unwrap().port();
    let ask = json!({"key": key, "tunnel": port});
    let (_, answer) = Phone::ask(mac.server.port(), &print, ask.clone()).await;
    assert_eq!(answer["refused"], "port");
    mac.server.allow_ports(HashSet::from([port]));
    tokio::spawn(async move {
        let (mut socket, _) = page.accept().await.unwrap();
        let mut asked = [0; 5];
        socket.read_exact(&mut asked).await.unwrap();
        socket.write_all(&asked).await.unwrap();
        socket.write_all(b" back").await.unwrap();
    });
    let (mut phone, answer) = Phone::ask(mac.server.port(), &print, ask).await;
    assert_eq!(answer["tunnel"], port);
    phone.0.write_all(b"hello").await.unwrap();
    phone.0.flush().await.unwrap();
    let mut got = Vec::new();
    timeout(Duration::from_secs(5), phone.0.read_to_end(&mut got)).await.unwrap().ok();
    assert_eq!(got, b"hello back");
}

#[tokio::test]
async fn closing_the_door_sends_everybody_home() {
    let mut mac = Mac::open("closing");
    let (mut phone, _, _) = mac.pair().await;
    let port = mac.server.port();
    let Mac { dir, .. } = &mac;
    let (other, events) = Server::start(Config { dir: dir.join("other"), port: 0, name: "Mac".into() }).unwrap();
    drop(std::mem::replace(&mut mac.server, other));
    mac.events = events;
    assert_eq!(phone.hear().await, None);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}
