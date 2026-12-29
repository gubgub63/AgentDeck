//! Who gets in, and what a connection may do.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, BufReader, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::{Event, OUTBOX, Shared, lock};

/// Time to say who one is.
const HELLO: Duration = Duration::from_secs(10);
/// The phone says something at least this often.
const SILENCE: Duration = Duration::from_secs(60);
/// Longest first line, from who knows whom.
const MAX_HELLO: u64 = 4 << 10;
/// Longest line of a paired phone.
const MAX_LINE: u64 = 1 << 20;
/// Strangers being heard at once, then connections of phones: a page opens many.
const STRANGERS: usize = 32;
const GUESTS: usize = 256;

type Stream = BufReader<TlsStream<TcpStream>>;

/// Answer the door until the server is dropped.
pub async fn keep(listener: TcpListener, tls: TlsAcceptor, shared: Arc<Shared>, mut changed: watch::Receiver<u64>) {
    let strangers = Arc::new(Semaphore::new(STRANGERS));
    let guests = Arc::new(Semaphore::new(GUESTS));
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            closed = changed.changed() => if closed.is_err() { return } else { continue },
        };
        let Ok((socket, _)) = accepted else {
            // Too many open files, most likely.
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        let Ok(waiting) = strangers.clone().try_acquire_owned() else { continue };
        let (tls, shared, guests, mut changed) = (tls.clone(), shared.clone(), guests.clone(), changed.clone());
        tokio::spawn(async move {
            let _ = socket.set_nodelay(true);
            let Ok(Some((stream, visit))) = timeout(HELLO, welcome(socket, tls, &shared)).await else { return };
            drop(waiting);
            let Ok(_seat) = guests.try_acquire_owned() else { return };
            let device = visit.device().to_string();
            let stay = async {
                match visit {
                    Visit::Talk { device } => talk(stream, device, &shared).await,
                    Visit::Tunnel { port, .. } => tunnel(stream, port).await,
                }
            };
            tokio::select! {
                () = stay => {}
                () = shown_out(&device, &shared, &mut changed) => {}
            }
        });
    }
}

/// Ends when the user removes this phone, or closes the door.
async fn shown_out(device: &str, shared: &Shared, changed: &mut watch::Receiver<u64>) {
    while lock(&shared.devices).has(device) && changed.changed().await.is_ok() {}
}

enum Visit {
    Talk { device: String },
    Tunnel { device: String, port: u16 },
}

impl Visit {
    fn device(&self) -> &str {
        match self {
            Self::Talk { device } | Self::Tunnel { device, .. } => device,
        }
    }
}

/// Encryption, then the first line: `{"pair": code, "name"}`, `{"key"}` or `{"key", "tunnel": port}`.
async fn welcome(socket: TcpStream, tls: TlsAcceptor, shared: &Shared) -> Option<(Stream, Visit)> {
    let mut stream = BufReader::new(tls.accept(socket).await.ok()?);
    let hello = read(&mut stream, MAX_HELLO).await?;
    let (answer, visit) = judge(&hello, shared);
    say(&mut stream, &answer).await?;
    match visit {
        Some(visit) => Some((stream, visit)),
        None => {
            let _ = stream.shutdown().await;
            None
        }
    }
}

fn judge(hello: &Value, shared: &Shared) -> (Value, Option<Visit>) {
    let refuse = |why: &str| (json!({"refused": why}), None);
    if let Some(code) = hello["pair"].as_str() {
        {
            let mut offer = lock(&shared.code);
            // Hashes again: see `Devices::with_key`.
            let same = |good: &str| crate::identity::hash(good.as_bytes()) == crate::identity::hash(code.as_bytes());
            if !offer.as_ref().is_some_and(|(good, until)| Instant::now() < *until && same(good)) {
                return refuse("code");
            }
            *offer = None;
        }
        let added = lock(&shared.devices).add(hello["name"].as_str().unwrap_or_default());
        return match added {
            Ok((device, key)) => {
                let _ = shared.events.send(Event::Devices);
                (json!({"key": key, "mac": shared.name}), Some(Visit::Talk { device }))
            }
            Err(_) => refuse("disk"),
        };
    }
    let device = hello["key"].as_str().and_then(|key| Some(lock(&shared.devices).with_key(key)?.id.clone()));
    let Some(device) = device else { return refuse("key") };
    match hello.get("tunnel") {
        None => (json!({"mac": shared.name}), Some(Visit::Talk { device })),
        Some(port) => match port.as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| lock(&shared.ports).contains(p)) {
            Some(port) => (json!({"tunnel": port}), Some(Visit::Tunnel { device, port })),
            None => refuse("port"),
        },
    }
}

async fn read<R: AsyncRead + Unpin>(stream: &mut BufReader<R>, max: u64) -> Option<Value> {
    let mut line = Vec::new();
    stream.take(max).read_until(b'\n', &mut line).await.ok()?;
    if line.last() != Some(&b'\n') {
        return None;
    }
    serde_json::from_slice(&line).ok()
}

async fn say(stream: &mut Stream, message: &Value) -> Option<()> {
    stream.write_all(format!("{message}\n").as_bytes()).await.ok()?;
    stream.flush().await.ok()
}

async fn talk(stream: Stream, device: String, shared: &Shared) {
    static COUNT: AtomicU64 = AtomicU64::new(1);
    /// Says goodbye however the visit ends.
    struct Guest<'a>(u64, &'a Shared);
    impl Drop for Guest<'_> {
        fn drop(&mut self) {
            let _ = self.1.events.send(Event::Left { client: self.0 });
        }
    }
    let client = COUNT.fetch_add(1, Ordering::Relaxed);
    let (out, mut outbox) = mpsc::channel::<String>(OUTBOX);
    lock(&shared.devices).seen(&device);
    if shared.events.send(Event::Joined { client, device, out }).is_err() {
        return;
    }
    let _guest = Guest(client, shared);
    let (reader, mut writer) = tokio::io::split(stream);
    // Its own buffer: what the first one had already read comes through it.
    let mut reader = BufReader::new(reader);
    let hear = async {
        while let Ok(Some(message)) = timeout(SILENCE, read(&mut reader, MAX_LINE)).await {
            if message.get("ping").is_none() && shared.events.send(Event::Said { client, message }).is_err() {
                return;
            }
        }
    };
    let speak = async {
        while let Some(mut message) = outbox.recv().await {
            message.push('\n');
            if writer.write_all(message.as_bytes()).await.is_err() || writer.flush().await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = hear => {}
        () = speak => {}
    }
}

/// Dev servers listen on one of the two local addresses.
async fn tunnel(mut stream: Stream, port: u16) {
    let mut local = match TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
        Ok(local) => local,
        Err(_) => match TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await {
            Ok(local) => local,
            Err(_) => return,
        },
    };
    let _ = local.set_nodelay(true);
    let _ = copy_bidirectional(&mut stream, &mut local).await;
}
