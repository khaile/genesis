//! A real S3-compatible server for the library tests.
//!
//! `s3s` speaks the S3 REST API over HTTP and `s3s-fs` stores objects in a temp
//! directory, so tests exercise the actual S3 adapter instead of an in-memory
//! stand-in. The server runs on its own thread and stops when the fixture is
//! dropped.

use std::{
    collections::HashSet,
    future::Future,
    net::TcpListener,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use hyper_util::rt::{TokioExecutor, TokioIo};
use s3s::{
    S3Result,
    access::{S3Access, S3AccessContext},
    auth::SimpleAuth,
    service::S3ServiceBuilder,
};
use s3s_fs::FileSystem;
use tempfile::TempDir;

use crate::config::BucketConfig;

use super::object_store::Bucket;

const ACCESS_KEY: &str = "test-access";
const SECRET_KEY: &str = "test-secret";
const BUCKET: &str = "books";

/// A running S3 server backed by a temp directory, with the convenience
/// helpers the tests used to get from the in-memory store.
#[derive(Clone)]
pub(super) struct TestS3 {
    inner: Arc<Inner>,
}

struct Inner {
    endpoint: String,
    _root: TempDir,
    access: FaultyAccess,
    shutdown: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

/// One-shot gate for a single S3 call. The server sets `started` and waits
/// until the test releases it, so a removal can land at a known point in sync.
struct Hold {
    armed: AtomicBool,
    started: AtomicBool,
    release: tokio::sync::Notify,
}

impl Hold {
    fn new() -> Self {
        Self {
            armed: AtomicBool::new(false),
            started: AtomicBool::new(false),
            release: tokio::sync::Notify::new(),
        }
    }

    fn arm(&self) {
        self.started.store(false, Ordering::SeqCst);
        self.armed.store(true, Ordering::SeqCst);
    }

    async fn enter(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.started.store(true, Ordering::SeqCst);
            self.release.notified().await;
        }
    }

    fn wait_started(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !self.started.load(Ordering::SeqCst) {
            assert!(
                std::time::Instant::now() < deadline,
                "the sync never reached the held bucket call"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn release(&self) {
        self.release.notify_one();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.lock().unwrap().take() {
            let _ = shutdown.send(());
        }
    }
}

impl TestS3 {
    pub fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();

        let access = FaultyAccess {
            fail_delete: Arc::new(Mutex::new(HashSet::new())),
            list_hold: Arc::new(Hold::new()),
            get_hold: Arc::new(Hold::new()),
            put_hold: Arc::new(Hold::new()),
            get_count: Arc::new(AtomicU64::new(0)),
        };
        let server_access = access.clone();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();

        let server_root = root.path().to_path_buf();
        std::thread::Builder::new()
            .name("genesis-test-s3".into())
            .spawn(move || serve(listener, server_root, server_access, shutdown_rx))
            .unwrap();

        Self {
            inner: Arc::new(Inner {
                endpoint,
                _root: root,
                access,
                shutdown: Mutex::new(Some(shutdown_tx)),
            }),
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.inner.endpoint
    }

    pub fn config(&self) -> BucketConfig {
        BucketConfig {
            namespace: "test".into(),
            bucket: BUCKET.into(),
            prefix: "pdfs".into(),
            access_key: ACCESS_KEY.into(),
            secret_key: SECRET_KEY.into(),
            ..Default::default()
        }
    }

    fn bucket(&self) -> Bucket {
        Bucket::s3_at(self.config(), self.inner.endpoint.clone())
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// Add an object, like the old in-memory store did.
    pub fn insert(&self, key: &str, bytes: Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("object");
        std::fs::write(&path, &bytes).unwrap();
        Self::block_on(self.bucket().put_file(key, &path)).unwrap();
    }

    /// Remove an object, as another device would from a shared bucket.
    pub fn remove(&self, key: &str) {
        Self::block_on(self.bucket().delete(key)).unwrap();
    }

    /// Every object key, sorted.
    pub fn keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = Self::block_on(self.bucket().list(""))
            .unwrap()
            .into_iter()
            .map(|object| object.key)
            .collect();
        keys.sort();
        keys
    }

    /// Hold the next bucket listing until [`Self::release_list`].
    pub fn hold_next_list(&self) {
        self.inner.access.list_hold.arm();
    }

    /// Block until the held listing has started.
    pub fn wait_for_list(&self) {
        self.inner.access.list_hold.wait_started();
    }

    /// Let the held listing finish.
    pub fn release_list(&self) {
        self.inner.access.list_hold.release();
    }

    /// Hold the next object download until [`Self::release_get`].
    pub fn hold_next_get(&self) {
        self.inner.access.get_hold.arm();
    }

    /// Block until the held download has started.
    pub fn wait_for_get(&self) {
        self.inner.access.get_hold.wait_started();
    }

    /// Let the held download finish.
    pub fn release_get(&self) {
        self.inner.access.get_hold.release();
    }

    /// Hold the next object upload until [`Self::release_put`].
    pub fn hold_next_put(&self) {
        self.inner.access.put_hold.arm();
    }

    /// Block until the held upload has started.
    pub fn wait_for_put(&self) {
        self.inner.access.put_hold.wait_started();
    }

    /// Let the held upload finish.
    pub fn release_put(&self) {
        self.inner.access.put_hold.release();
    }

    /// How many `GetObject` calls have run since the last take, then reset.
    pub fn take_get_count(&self) -> u64 {
        self.inner.access.get_count.swap(0, Ordering::SeqCst)
    }

    /// Make the next delete of `key` fail.
    pub fn fail_next_delete(&self, key: &str) {
        self.inner
            .access
            .fail_delete
            .lock()
            .unwrap()
            .insert(key.to_string());
    }
}

/// Reject the next delete of a marked key, so the sync retry paths are
/// exercised against the real adapter. List, get, and put holds let a test
/// pause sync at those calls without changing product logic.
#[derive(Clone)]
struct FaultyAccess {
    fail_delete: Arc<Mutex<HashSet<String>>>,
    list_hold: Arc<Hold>,
    get_hold: Arc<Hold>,
    put_hold: Arc<Hold>,
    get_count: Arc<AtomicU64>,
}

#[async_trait]
impl S3Access for FaultyAccess {
    async fn check(&self, cx: &mut S3AccessContext<'_>) -> S3Result<()> {
        let op = cx.s3_op().name();
        if op.contains("List") {
            self.list_hold.enter().await;
        }
        if op == "GetObject" {
            self.get_count.fetch_add(1, Ordering::SeqCst);
            self.get_hold.enter().await;
        }
        if op == "PutObject" {
            self.put_hold.enter().await;
        }
        if op == "DeleteObject"
            && let Some((_, key)) = cx.s3_path().as_object()
            && self.fail_delete.lock().unwrap().remove(key)
        {
            return Err(s3s::s3_error!(InternalError, "injected delete failure"));
        }
        Ok(())
    }
}

fn serve(
    listener: TcpListener,
    root: PathBuf,
    access: FaultyAccess,
    mut shutdown: tokio::sync::oneshot::Receiver<()>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async move {
        // `put_object` creates missing buckets, but listing and head need one.
        std::fs::create_dir_all(root.join(BUCKET)).unwrap();
        let fs = FileSystem::new(&root).unwrap();
        let mut builder = S3ServiceBuilder::new(fs);
        builder.set_auth(SimpleAuth::from_single(ACCESS_KEY, SECRET_KEY));
        builder.set_access(access);
        let service = builder.build();

        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                accepted = listener.accept() => {
                    let Ok((socket, _)) = accepted else { break };
                    let service = service.clone();
                    tokio::spawn(async move {
                        let server =
                            hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
                        let _ = server
                            .serve_connection(TokioIo::new(socket), service)
                            .await;
                    });
                }
            }
        }
    });
}
