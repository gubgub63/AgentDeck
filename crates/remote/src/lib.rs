//! The door a paired phone comes in by: one encrypted port of this Mac, closed unless the user
//! opened it.
//!
//! - Everything goes through TLS 1.3. The certificate is made here and signed by nobody: the QR
//!   code carries its fingerprint, and the phone talks to that very certificate only.
//! - A phone gets in with the code of an [`Offer`], good once and for a few minutes. It is given a
//!   key of its own, of which only the hash is kept, and that the user can take back.
//! - Messages are JSON, one per line. A connection may instead ask for a tunnel to a port of this
//!   Mac, among the ones the app allows: that is how the phone shows a dev server.

mod devices;
mod door;
mod identity;
mod net;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

pub use devices::Device;
use devices::Devices;

/// Port the phone looks for.
pub const PORT: u16 = 47620;
/// Life of a QR code.
pub const OFFER_FOR: Duration = Duration::from_secs(5 * 60);
/// Messages waiting for a slow phone before the app is told to hold back.
const OUTBOX: usize = 32;

pub struct Config {
    /// Where the certificate and the paired phones are kept.
    pub dir: PathBuf,
    /// [`PORT`], or 0 for any free one.
    pub port: u16,
    /// Name of this Mac, as the phone shows it.
    pub name: String,
}

pub enum Event {
    /// A paired phone is connected. `out` takes the messages for it; it is full when the phone lags.
    Joined { client: u64, device: String, out: mpsc::Sender<String> },
    Said { client: u64, message: Value },
    Left { client: u64 },
    /// The list of phones changed.
    Devices,
}

/// What the QR code says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub link: String,
    pub until: Instant,
}

struct Shared {
    name: String,
    port: u16,
    fingerprint: String,
    devices: Mutex<Devices>,
    /// The code of the QR on screen.
    code: Mutex<Option<(String, Instant)>>,
    ports: Mutex<HashSet<u16>>,
    events: mpsc::UnboundedSender<Event>,
}

/// Nothing here stays broken by a panic elsewhere.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Open while it lives.
pub struct Server {
    shared: Arc<Shared>,
    /// Bumped when a phone is removed; closed when the server stops.
    changed: watch::Sender<u64>,
}

impl Server {
    /// Needs a tokio runtime around it.
    pub fn start(config: Config) -> anyhow::Result<(Self, mpsc::UnboundedReceiver<Event>)> {
        let identity = identity::Identity::open(&config.dir)?;
        let listener = net::listen(config.port).with_context(|| format!("port {}", config.port))?;
        let port = listener.local_addr()?.port();
        let (events, receive) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            name: config.name,
            port,
            fingerprint: identity.fingerprint.clone(),
            devices: Mutex::new(Devices::open(&config.dir)),
            code: Mutex::new(None),
            ports: Mutex::default(),
            events,
        });
        let (changed, watch) = watch::channel(0);
        tokio::spawn(door::keep(listener, identity.acceptor()?, shared.clone(), watch));
        Ok((Self { shared, changed }, receive))
    }

    pub fn port(&self) -> u16 {
        self.shared.port
    }

    /// Let one more phone in. The previous code stops working.
    pub fn offer(&self) -> anyhow::Result<Offer> {
        let code = identity::secret()?;
        let until = Instant::now() + OFFER_FOR;
        let link = format!(
            "agentdeck://pair?v=1&h={}&p={}&f={}&c={code}",
            net::addresses().join(","),
            self.shared.port,
            self.shared.fingerprint,
        );
        *lock(&self.shared.code) = Some((code, until));
        Ok(Offer { link, until })
    }

    pub fn withdraw_offer(&self) {
        *lock(&self.shared.code) = None;
    }

    pub fn devices(&self) -> Vec<Device> {
        lock(&self.shared.devices).all().to_vec()
    }

    /// Forget a phone and cut it off at once.
    pub fn revoke(&self, id: &str) -> anyhow::Result<()> {
        let done = lock(&self.shared.devices).remove(id);
        self.changed.send_modify(|n| *n += 1);
        let _ = self.shared.events.send(Event::Devices);
        done
    }

    /// Ports of this Mac a phone may reach.
    pub fn allow_ports(&self, ports: HashSet<u16>) {
        *lock(&self.shared.ports) = ports;
    }
}

/// Where a phone can find this Mac now, best guess first.
pub fn addresses() -> Vec<String> {
    net::addresses()
}
