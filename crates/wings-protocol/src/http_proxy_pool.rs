//! Process-wide cached `reqwest::Client` pair and shared `"wings-http-proxy"`
//! Tokio runtime backing [`super::HttpProxyClient`] and OAuth ticket minting.

use std::future::Future;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use super::{CONNECT_TIMEOUT, ProxyError, REQUEST_TIMEOUT, pin_localhost_loopback};

/// Keep idle HTTP sockets slightly shorter than common NAT/firewall idle timeouts.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

struct CachedSlot<T> {
    slot: OnceLock<T>,
    init: Mutex<()>,
    #[cfg(test)]
    builds: AtomicUsize,
}

impl<T> CachedSlot<T> {
    const fn new() -> Self {
        Self {
            slot: OnceLock::new(),
            init: Mutex::new(()),
            #[cfg(test)]
            builds: AtomicUsize::new(0),
        }
    }

    fn get_or_try_init<E>(&self, build: impl FnOnce() -> Result<T, E>) -> Result<&T, E> {
        if let Some(value) = self.slot.get() {
            return Ok(value);
        }
        let _guard = self.init.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = self.slot.get() {
            return Ok(value);
        }
        #[cfg(test)]
        self.builds.fetch_add(1, Ordering::Relaxed);
        let built = build()?;
        let _ = self.slot.set(built);
        Ok(self.slot.get().expect("initialized above"))
    }
}

struct ResettableSlot<T> {
    slot: Mutex<Option<Arc<T>>>,
    #[cfg(test)]
    builds: AtomicUsize,
}

impl<T> ResettableSlot<T> {
    const fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            #[cfg(test)]
            builds: AtomicUsize::new(0),
        }
    }

    fn get_or_try_init<E>(&self, build: impl FnOnce() -> Result<T, E>) -> Result<Arc<T>, E> {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(value) = guard.as_ref() {
            return Ok(Arc::clone(value));
        }
        #[cfg(test)]
        self.builds.fetch_add(1, Ordering::Relaxed);
        let built = Arc::new(build()?);
        *guard = Some(Arc::clone(&built));
        Ok(built)
    }

    fn clear(&self) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    }
}

struct ClientPair {
    https: ResettableSlot<reqwest::Client>,
    loopback: ResettableSlot<reqwest::Client>,
    gzip: bool,
}

impl ClientPair {
    const fn new(gzip: bool) -> Self {
        Self {
            https: ResettableSlot::new(),
            loopback: ResettableSlot::new(),
            gzip,
        }
    }

    fn get(&self, no_proxy: bool) -> Result<Arc<reqwest::Client>, ProxyError> {
        if no_proxy {
            self.loopback
                .get_or_try_init(|| build_client(true, self.gzip))
        } else {
            self.https
                .get_or_try_init(|| build_client(false, self.gzip))
        }
    }

    fn clear(&self) {
        self.https.clear();
        self.loopback.clear();
    }
}

pub(super) struct SyncEngine {
    pub(super) runtime: tokio::runtime::Runtime,
}

static CLIENTS: ClientPair = ClientPair::new(true);
static CLIENTS_RAW: ClientPair = ClientPair::new(false);
static SYNC_ENGINE: CachedSlot<SyncEngine> = CachedSlot::new();

fn build_client(no_proxy: bool, gzip: bool) -> Result<reqwest::Client, ProxyError> {
    // Keep cookie_store off and default headers empty so cached clients never
    // bleed cookies or credentials across profiles, connections, or hosts.
    let mut builder = pin_localhost_loopback(reqwest::Client::builder())
        .user_agent(super::WINGS_USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT);
    if !gzip {
        builder = builder.no_gzip();
    }
    if no_proxy {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|_| ProxyError::Transport("failed to initialize HTTP client"))
}

pub(crate) fn cached_client(no_proxy: bool) -> Result<Arc<reqwest::Client>, ProxyError> {
    CLIENTS.get(no_proxy)
}

/// Returns a pooled client with auto-gzip disabled for `Range`/`206` downloads,
/// file streaming, and audio routes whose bytes must pass through untouched.
pub(crate) fn cached_client_raw(no_proxy: bool) -> Result<Arc<reqwest::Client>, ProxyError> {
    CLIENTS_RAW.get(no_proxy)
}

/// Drops cached `reqwest::Client` handles so the next request after OS sleep or
/// a network route change opens a fresh socket instead of writing into a stale
/// keep-alive connection. In-flight requests retain their cloned handle.
pub fn reset_idle_pools() {
    CLIENTS.clear();
    CLIENTS_RAW.clear();
}

#[cfg(test)]
pub(crate) fn loopback_build_count() -> usize {
    CLIENTS.loopback.builds.load(Ordering::Relaxed)
}

pub(super) fn sync_engine() -> Result<&'static SyncEngine, ProxyError> {
    SYNC_ENGINE.get_or_try_init(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("wings-http-proxy")
            .enable_all()
            .build()
            .map_err(|_| ProxyError::Transport("failed to start proxy runtime"))?;
        Ok(SyncEngine { runtime })
    })
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs `fut` on the process-wide `'static` `"wings-http-proxy"` Tokio runtime
/// so pooled HTTP sockets and timers stay independent of caller runtimes that
/// may drop before the cached client is reused. Dropping the returned future
/// aborts the spawned worker task.
pub(crate) async fn run_on_pool<F, T>(fut: F) -> Result<T, ProxyError>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let engine = sync_engine()?;
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.id() == engine.runtime.handle().id())
    {
        return Ok(fut.await);
    }
    let mut handle = AbortOnDrop(engine.runtime.spawn(fut));
    (&mut handle.0)
        .await
        .map_err(|_| ProxyError::Transport("proxy runtime worker exited"))
}

pub(crate) fn spawn_on_pool<F>(fut: F) -> Result<tokio::task::AbortHandle, ProxyError>
where
    F: Future<Output = ()> + Send + 'static,
{
    Ok(sync_engine()?.runtime.spawn(fut).abort_handle())
}

pub(crate) fn run_sync<F, T>(fut: F) -> Result<T, ProxyError>
where
    F: Future<Output = Result<T, ProxyError>> + Send + 'static,
    T: Send + 'static,
{
    let engine = sync_engine()?;
    if tokio::runtime::Handle::try_current().is_ok() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        engine.runtime.spawn(async move {
            let _ = tx.send(fut.await);
        });
        rx.recv()
            .map_err(|_| ProxyError::Transport("proxy runtime worker exited"))?
    } else {
        engine.runtime.block_on(fut)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Barrier, Mutex, mpsc};
    use std::time::Duration;

    use super::*;
    use crate::api::Connection;
    use crate::http_proxy::{HttpProxyClient, ProxyError, ProxyRequest};

    fn current_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn read_http_head(stream: &mut TcpStream) -> Option<String> {
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).ok()?;
            buf.push(byte[0]);
        }
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    #[test]
    fn cached_clients_are_lazy_reused_distinct_and_recover() {
        let pair = Arc::new(ClientPair::new(true));
        assert!(pair.loopback.is_empty());
        assert!(pair.https.is_empty());
        let local_a = pair.get(true).unwrap();
        let local_b = pair.get(true).unwrap();
        assert!(Arc::ptr_eq(&local_a, &local_b));
        assert_eq!(pair.loopback.builds.load(Ordering::Relaxed), 1);
        assert!(pair.https.is_empty());
        assert_eq!(pair.https.builds.load(Ordering::Relaxed), 0);

        let barrier = Arc::new(Barrier::new(4));
        let mut joins = Vec::new();
        for _ in 0..4 {
            let (p, b) = (Arc::clone(&pair), Arc::clone(&barrier));
            joins.push(std::thread::spawn(move || {
                b.wait();
                Arc::as_ptr(&p.get(false).unwrap()) as usize
            }));
        }
        let remote_ptrs: Vec<usize> = joins.into_iter().map(|j| j.join().unwrap()).collect();
        assert!(remote_ptrs.iter().all(|&ptr| ptr == remote_ptrs[0]));
        assert_ne!(remote_ptrs[0], Arc::as_ptr(&local_a) as usize);
        assert_eq!(pair.https.builds.load(Ordering::Relaxed), 1);

        // Clearing the pair drops cached handles so the next caller gets a fresh pool.
        pair.clear();
        assert!(pair.loopback.is_empty());
        assert!(pair.https.is_empty());
        let local_c = pair.get(true).unwrap();
        assert!(!Arc::ptr_eq(&local_a, &local_c));
        assert_eq!(pair.loopback.builds.load(Ordering::Relaxed), 2);

        let retry = CachedSlot::<u32>::new();
        assert_eq!(retry.get_or_try_init(|| Err("transient")), Err("transient"));
        assert!(retry.slot.get().is_none());
        assert_eq!(*retry.get_or_try_init::<&str>(|| Ok(42)).unwrap(), 42);
        assert_eq!(*retry.get_or_try_init::<&str>(|| Ok(99)).unwrap(), 42);
        assert_eq!(retry.builds.load(Ordering::Relaxed), 2);

        let poisoned = CachedSlot::<u32>::new();
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let _ = poisoned.get_or_try_init::<&str>(|| panic!("init panic"));
        }));
        assert!(panicked.is_err());
        assert!(poisoned.init.is_poisoned());
        assert_eq!(*poisoned.get_or_try_init::<&str>(|| Ok(7)).unwrap(), 7);
        assert_eq!(poisoned.builds.load(Ordering::Relaxed), 2);

        // Constructing a proxy client for an HTTPS gateway or rejecting an invalid
        // request must not eagerly initialize the process-wide HTTPS client.
        let https_before = CLIENTS.https.builds.load(Ordering::Relaxed);
        let remote = HttpProxyClient::new(Connection {
            url: "https://gateway.example.test".into(),
            ..Default::default()
        })
        .unwrap();
        let bad = ProxyRequest {
            method: "GET".into(),
            path: "/not-api".into(),
            ..Default::default()
        };
        assert!(matches!(
            remote.forward(&bad),
            Err(ProxyError::InvalidPath(_))
        ));
        assert_eq!(CLIENTS.https.builds.load(Ordering::Relaxed), https_before);
        let g_local = cached_client(true).unwrap();
        let local_after = CLIENTS.loopback.builds.load(Ordering::Relaxed);
        assert!(Arc::ptr_eq(&g_local, &cached_client(true).unwrap()));
        assert_eq!(CLIENTS.loopback.builds.load(Ordering::Relaxed), local_after);

        let g_remote = cached_client(false).unwrap();
        assert!(Arc::ptr_eq(&g_remote, &cached_client(false).unwrap()));
        assert!(!Arc::ptr_eq(&g_local, &g_remote));
        assert_eq!(
            CLIENTS.https.builds.load(Ordering::Relaxed),
            https_before + 1
        );
    }

    #[test]
    fn repeated_proxy_clients_share_single_static_sync_engine() {
        let first = HttpProxyClient::new(Connection {
            url: "http://127.0.0.1:9".into(),
            ..Default::default()
        })
        .unwrap();
        let first_ptr = std::ptr::from_ref(first.sync_engine().unwrap());
        for port in 10..30 {
            let client = HttpProxyClient::new(Connection {
                url: format!("http://127.0.0.1:{port}"),
                token: format!("tok-{port}"),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(std::ptr::from_ref(client.sync_engine().unwrap()), first_ptr);
        }
        assert_eq!(SYNC_ENGINE.builds.load(Ordering::Relaxed), 1);

        let rt = current_rt();
        let mut worker_ids = HashSet::new();
        for _ in 0..20 {
            let (name, tid) = rt
                .block_on(run_on_pool(async {
                    (
                        std::thread::current().name().map(str::to_owned),
                        std::thread::current().id(),
                    )
                }))
                .unwrap();
            assert_eq!(name.as_deref(), Some("wings-http-proxy"));
            worker_ids.insert(tid);
        }
        assert!(!worker_ids.is_empty() && worker_ids.len() <= 2);
    }

    #[test]
    fn forward_async_survives_caller_runtime_drop_and_isolates_requests() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            let responses = [
                ("Set-Cookie: wings_test=1; Path=/\r\n", "keep-alive", "n1"),
                ("", "close", "n2"),
            ];
            let mut idx = 0;
            while idx < responses.len() {
                let (mut stream, _) = listener.accept().unwrap();
                while idx < responses.len() {
                    let Some(head) = read_http_head(&mut stream) else {
                        break;
                    };
                    seen_srv.lock().unwrap().push(head.to_ascii_lowercase());
                    let (extra, conn, body) = responses[idx];
                    let raw = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n{extra}Content-Length: {}\r\nConnection: {conn}\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(raw.as_bytes()).unwrap();
                    stream.flush().unwrap();
                    idx += 1;
                    if conn == "close" {
                        break;
                    }
                }
            }
        });

        let req = ProxyRequest {
            method: "GET".into(),
            path: "/api/status".into(),
            ..Default::default()
        };
        let rt1 = current_rt();
        let c1 = HttpProxyClient::new(Connection {
            url: base.clone(),
            token: "tok-rt1".into(),
            ..Default::default()
        })
        .unwrap();
        let r1 = rt1.block_on(c1.forward_async(&req)).unwrap();
        assert_eq!((r1.status, r1.body.as_slice()), (200, b"n1".as_slice()));
        drop(rt1);

        let rt2 = current_rt();
        let c2 = HttpProxyClient::new(Connection {
            url: base,
            token: "tok-rt2".into(),
            ..Default::default()
        })
        .unwrap();
        let r2 = rt2.block_on(c2.forward_async(&req)).unwrap();
        assert_eq!((r2.status, r2.body.as_slice()), (200, b"n2".as_slice()));
        drop(rt2);

        server.join().unwrap();
        let heads = seen.lock().unwrap();
        assert_eq!(heads.len(), 2);
        assert!(heads[0].contains("x-hermes-session-token: tok-rt1\r\n"));
        assert!(heads[1].contains("x-hermes-session-token: tok-rt2\r\n"));
        assert!(!heads[1].contains("tok-rt1"));
        assert!(!heads[1].contains("cookie:"));
    }

    #[test]
    fn run_on_pool_aborts_worker_task_when_caller_future_drops() {
        struct DropSignal(mpsc::Sender<()>);
        impl Drop for DropSignal {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (dropped_tx, dropped_rx) = mpsc::channel();
        let rt = current_rt();
        rt.block_on(async {
            let fut = run_on_pool(async move {
                let _guard = DropSignal(dropped_tx);
                let _ = started_tx.send(());
                std::future::pending::<()>().await;
            });
            let mut fut = std::pin::pin!(fut);
            tokio::select! {
                _ = &mut fut => panic!("pending future resolved"),
                res = started_rx => res.unwrap(),
            }
        });
        dropped_rx.recv_timeout(Duration::from_secs(15)).unwrap();
    }
}
