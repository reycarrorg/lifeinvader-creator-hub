use super::*;
use axum::{Router, body::{Body, to_bytes}, routing::post};
use std::sync::Arc;

struct Fixture {
    app: App,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_storage(false)
    }

    fn with_storage(persistent: bool) -> Self {
        let root = std::env::temp_dir().join(format!("film-roll-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let db = if persistent {
            Connection::open(root.join("film-roll.sqlite3")).unwrap()
        } else {
            Connection::open_in_memory().unwrap()
        };
        crate::init(&db).unwrap();
        init(&db).unwrap();
        crate::controller_store::init(&db).unwrap();
        let app = App {
            db: Arc::new(Mutex::new(db)),
            media: root.clone(),
            log_dir: root.join("logs"),
            cache_scope: "import-test".to_owned(),
            controller_ui: Arc::new(crate::controller_ui_lifetime::Lifetime::new(false)),
            controller_catalog: None,
            controller_manual: Arc::new(crate::controller_manual::Unavailable),
            controller_ops: Arc::new(crate::controller_ops::Unavailable),
            controller_worker: Arc::new(crate::controller_worker::Unavailable),
        };
        Self { app, root }
    }

    fn reopen(&self) {
        let mut db = self.app.db.lock().unwrap();
        let old = std::mem::replace(&mut *db, Connection::open_in_memory().unwrap());
        drop(old);
        *db = Connection::open(self.root.join("film-roll.sqlite3")).unwrap();
        crate::init(&db).unwrap();
        init(&db).unwrap();
    }

    async fn submit(&self, parts: &[(&str, &str)]) -> StatusCode {
        let mut body = String::new();
        for (disposition, contents) in parts {
            body.push_str(&format!(
                "--test-boundary\r\nContent-Disposition: form-data; {disposition}\r\n\r\n{contents}\r\n"
            ));
        }
        body.push_str("--test-boundary--\r\n");
        let request = Request::post("/import")
            .header("content-type", "multipart/form-data; boundary=test-boundary")
            .body(Body::from(body))
            .unwrap();
        Router::new()
            .route("/import", post(import_file))
            .with_state(self.app.clone())
            .oneshot(request)
            .await
            .unwrap()
            .status()
    }

    fn drops(&self) -> PathBuf {
        self.root.join("sources").join("Snapmatic Drops")
    }

    fn clips(&self) -> Vec<String> {
        let db = self.app.db.lock().unwrap();
        db.prepare("SELECT path FROM workspace_film_roll")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(mut db) = self.app.db.lock() {
            *db = Connection::open_in_memory().unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

const FILE: &str = "name=\"file\"; filename=\"demo.MP4\"";

#[tokio::test]
async fn metadata_before_file_is_not_saved_as_video() {
    let f = Fixture::new();
    for payload in ["first", "second"] {
        let parts = [("name=\"caption\"", "metadata"), (FILE, payload)];
        assert_eq!(f.submit(&parts).await, StatusCode::OK);
    }
    let clips = f.clips();
    assert_eq!(clips.len(), 2);
    assert_ne!(clips[0], clips[1]);
    let mut contents = Vec::new();
    for relative in clips {
        assert!(relative.starts_with("Snapmatic Drops/demo-") && relative.ends_with(".mp4"));
        contents.push(std::fs::read_to_string(f.root.join("sources").join(relative)).unwrap());
    }
    contents.sort();
    assert_eq!(contents, ["first", "second"]);
}

#[tokio::test]
async fn require_exactly_one_named_video_before_writing() {
    let f = Fixture::new();
    for parts in [
        vec![("name=\"caption\"", "metadata")],
        vec![("name=\"file\"", "no filename")],
        vec![("name=\"file\"; filename=\"demo\"", "no extension")],
        vec![(FILE, "")],
        vec![(FILE, "first"), (FILE, "second")],
        vec![("name=\"file\"; filename=\"demo.txt\"", "text")],
    ] {
        assert_eq!(f.submit(&parts).await, StatusCode::BAD_REQUEST);
        assert!(f.clips().is_empty());
        assert!(!f.drops().exists());
    }
}

#[tokio::test]
async fn failed_insert_removes_only_the_new_file_and_allows_retry() {
    let f = Fixture::new();
    let parts = [(FILE, "sample")];
    assert_eq!(f.submit(&parts).await, StatusCode::OK);
    let old = f.clips();
    let original = f.root.join("sources").join(&old[0]);
    f.app.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER reject_clip BEFORE INSERT ON workspace_film_roll
         BEGIN SELECT RAISE(ABORT, 'disposable test'); END;"
    ).unwrap();
    assert_eq!(f.submit(&parts).await, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(f.clips(), old);
    assert_eq!(std::fs::read(original).unwrap(), b"sample");
    assert_eq!(std::fs::read_dir(f.drops()).unwrap().count(), 1);
    f.app.db
        .lock()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_clip")
        .unwrap();
    assert_eq!(f.submit(&parts).await, StatusCode::OK);
    assert_eq!(f.clips().len(), 2);
}

#[tokio::test]
async fn unavailable_root_setting_cannot_report_a_successful_import() {
    let f = Fixture::new();
    f.app.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER reject_root BEFORE INSERT ON settings
         WHEN NEW.key = 'source_root'
         BEGIN SELECT RAISE(ABORT, 'disposable test'); END;"
    ).unwrap();
    let status = f.submit(&[(FILE, "sample")]).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(f.clips().is_empty());
    assert!(!f.drops().exists());
}

#[tokio::test]
async fn failed_first_import_does_not_register_a_source_or_setting() {
    let f = Fixture::new();
    f.app.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER reject_first BEFORE INSERT ON workspace_film_roll
         BEGIN SELECT RAISE(IGNORE); END;"
    ).unwrap();
    assert_eq!(f.submit(&[(FILE, "sample")]).await, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(f.clips().is_empty());
    let db = f.app.db.lock().unwrap();
    assert!(source::config(&db).unwrap().root.is_empty());
    let count: i64 = db.query_row(
        "SELECT count(*) FROM profiles WHERE url='https://local.snapmatic/drops'", [], |r| r.get(0)
    ).unwrap();
    assert_eq!(count, 0);
    assert!(!f.drops().exists() || std::fs::read_dir(f.drops()).unwrap().next().is_none());
}

#[tokio::test]
async fn failed_retry_keeps_archived_profile_and_original_folder() {
    let f = Fixture::new();
    let parts = [(FILE, "sample")];
    assert_eq!(f.submit(&parts).await, StatusCode::OK);
    f.app.db.lock().unwrap().execute_batch(
        "UPDATE profiles SET archived=1,source_folder='Retained' WHERE url='https://local.snapmatic/drops';
         CREATE TRIGGER reject_retry BEFORE INSERT ON workspace_film_roll
         BEGIN SELECT RAISE(ABORT, 'disposable test'); END;"
    ).unwrap();
    assert_eq!(f.submit(&parts).await, StatusCode::INTERNAL_SERVER_ERROR);
    let state: (i64, String) = f.app.db.lock().unwrap().query_row(
        "SELECT archived,source_folder FROM profiles WHERE url='https://local.snapmatic/drops'",
        [], |r| Ok((r.get(0)?, r.get(1)?))
    ).unwrap();
    assert_eq!(state, (1, "Retained".into()));
    assert_eq!(f.clips().len(), 1);
    assert_eq!(std::fs::read_dir(f.drops()).unwrap().count(), 1);
}

#[tokio::test]
async fn unavailable_configured_root_does_not_create_a_profile() {
    let f = Fixture::new();
    let missing = f.root.join("unavailable");
    f.app.db.lock().unwrap().execute(
        "INSERT OR REPLACE INTO settings(key,value) VALUES('source_root',?1)", [missing.to_str().unwrap()]
    ).unwrap();
    assert!(!f.submit(&[(FILE, "sample")]).await.is_success());
    let db = f.app.db.lock().unwrap();
    let count: i64 = db.query_row(
        "SELECT count(*) FROM profiles WHERE url='https://local.snapmatic/drops'", [], |r| r.get(0)
    ).unwrap();
    assert_eq!(count, 0);
    assert!(!missing.exists());
}

#[tokio::test]
async fn ignored_profile_insert_does_not_use_a_stale_row_id() {
    let f = Fixture::new();
    f.app.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER ignore_source BEFORE INSERT ON profiles
         BEGIN SELECT RAISE(IGNORE); END;"
    ).unwrap();
    assert_eq!(f.submit(&[(FILE, "sample")]).await, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(f.clips().is_empty());
    assert!(source::config(&f.app.db.lock().unwrap()).unwrap().root.is_empty());
    assert!(!f.drops().exists() || std::fs::read_dir(f.drops()).unwrap().next().is_none());
}

const SAMPLE: &[u8] = include_bytes!("../../tests/fixtures/snapmatic-local-preview.mp4");
const REQUEST_ID: &str = "d2e44dd4-d016-466e-99dc-5b119f349c70";

fn review_router(f: &Fixture) -> Router {
    crate::workspace::routes(f.app.clone())
        .layer(axum::middleware::from_fn(crate::local_only))
        .layer(axum::middleware::from_fn(crate::owner_review_policy))
        .with_state(f.app.clone())
}

fn sample_upload(bytes: &[u8], request_id: &str) -> Request {
    let mut body = b"--sample-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"sample.mp4\"\r\nContent-Type: video/mp4\r\n\r\n".to_vec();
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\r\n--sample-boundary--\r\n");
    Request::post("/api/workspace/film-roll/import-file")
        .header(header::HOST, "127.0.0.1:3847")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=sample-boundary")
        .header("Idempotency-Key", request_id)
        .body(Body::from(body)).unwrap()
}

async fn review_request(router: &Router, method: &str, path: &str, range: Option<&str>) -> Response {
    let mut request = Request::builder().method(method).uri(path)
        .header(header::HOST, "127.0.0.1:3847");
    if let Some(range) = range {
        request = request.header(header::RANGE, range);
    }
    router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap()
}

async fn body_json(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 100_000).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn interrupted_import_reuses_the_registered_original_after_reopen() {
    let f = Fixture::with_storage(true);
    let router = review_router(&f);
    let first = router.clone().oneshot(sample_upload(SAMPLE, REQUEST_ID)).await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    drop(first); // The browser never saw the receipt.
    let expected = f.clips();
    assert_eq!(expected.len(), 1);
    f.reopen();

    let retry = router.clone().oneshot(sample_upload(SAMPLE, REQUEST_ID)).await.unwrap();
    assert_eq!(retry.status(), StatusCode::OK);
    let receipt = body_json(retry).await;
    assert_eq!(receipt["file_name"].as_str().unwrap(), expected[0].rsplit('/').next().unwrap());
    assert_eq!(f.clips(), expected);
    assert_eq!(std::fs::read_dir(f.drops()).unwrap().count(), 1);

    let mut changed = SAMPLE.to_vec();
    changed[100] ^= 1;
    let conflict = router.clone().oneshot(sample_upload(&changed, REQUEST_ID)).await.unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(std::fs::read(f.root.join("sources").join(&expected[0])).unwrap(), SAMPLE);

    let independent = router.clone().oneshot(sample_upload(SAMPLE, "b8732e07-2eb3-41b3-a393-c4c89346d873")).await.unwrap();
    assert_eq!(independent.status(), StatusCode::OK);
    assert_ne!(body_json(independent).await["clip_id"], receipt["clip_id"]);
    assert_eq!(std::fs::read_dir(f.drops()).unwrap().count(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_retries_register_one_file_and_clip() {
    let f = Fixture::new();
    let router = review_router(&f);
    let first = tokio::spawn(router.clone().oneshot(sample_upload(SAMPLE, REQUEST_ID)));
    let second = tokio::spawn(router.oneshot(sample_upload(SAMPLE, REQUEST_ID)));
    let first = first.await.unwrap().unwrap();
    let second = second.await.unwrap().unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(body_json(first).await, body_json(second).await);
    assert_eq!(f.clips().len(), 1);
    assert_eq!(std::fs::read_dir(f.drops()).unwrap().count(), 1);
}

#[tokio::test]
async fn owner_review_original_can_be_restored_while_generated_preview_is_held() {
    let f = Fixture::with_storage(true);
    let router = review_router(&f);
    let first = router.clone().oneshot(sample_upload(SAMPLE, REQUEST_ID)).await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let receipt = body_json(first).await;
    let clip_id = receipt["clip_id"].as_str().unwrap();
    let original = format!("/api/clips/{clip_id}/video");
    let export = format!("/api/workspace/film-roll/{clip_id}/export");
    let generated = format!("/api/workspace/local-preview/{clip_id}/video");

    // A saved export has its own path and bytes, even for the same clip.
    let export_dir = exports_dir(&f.app);
    std::fs::create_dir(&export_dir).unwrap();
    let mut export_bytes = SAMPLE.to_vec();
    export_bytes.extend_from_slice(b"\x00\x00\x00\x08free");
    std::fs::write(export_dir.join("sample-export.mp4"), &export_bytes).unwrap();
    f.app.db.lock().unwrap().execute(
        "UPDATE workspace_film_roll SET exported_path='sample-export.mp4' WHERE clip_id=?1",
        [clip_id],
    ).unwrap();

    let page = review_request(&router, "GET", "/workspace", None).await;
    let html = to_bytes(page.into_body(), 250_000).await.unwrap();
    let html = std::str::from_utf8(&html).unwrap();
    assert!(html.contains("data-generated-preview=\"off\""));
    assert!(html.contains("id=\"preview-retry\""));
    assert!(!html.contains("fonts.googleapis.com"));
    for (verb, path) in [
        ("GET", "/api/workspace/local-preview"), ("HEAD", "/api/workspace/local-preview"),
        ("POST", "/api/workspace/local-preview"), ("GET", generated.as_str()), ("HEAD", generated.as_str()),
    ] {
        assert_eq!(review_request(&router, verb, path, None).await.status(), StatusCode::FORBIDDEN, "{verb} {path}");
    }

    let head = review_request(&router, "HEAD", &original, None).await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()[header::CONTENT_LENGTH], SAMPLE.len().to_string());
    assert!(to_bytes(head.into_body(), 4096).await.unwrap().is_empty());
    let first_range = review_request(&router, "GET", &original, Some("bytes=0-31")).await;
    assert_eq!(first_range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(to_bytes(first_range.into_body(), 4096).await.unwrap(), &SAMPLE[..32]);

    let saved = f.root.join("sources").join(&f.clips()[0]);
    let moved = f.root.join("temporarily-unavailable.mp4");
    std::fs::rename(&saved, &moved).unwrap();
    f.reopen();
    let index = review_request(&router, "GET", "/api/workspace", None).await;
    assert_eq!(index.status(), StatusCode::OK);
    let index = body_json(index).await;
    let row = index["index"].as_array().unwrap().iter().find(|row| row["clip_id"] == clip_id)
        .expect("the Film Roll keeps an imported original when playback is unavailable");
    assert_eq!(row["local_import"], true);
    assert_eq!(row["preview_available"], false);
    assert_eq!(row["export_url"], export);
    assert_eq!(review_request(&router, "GET", &original, None).await.status(), StatusCode::NOT_FOUND);
    let exported = review_request(&router, "GET", &export, None).await;
    assert_eq!(exported.status(), StatusCode::OK);
    assert_eq!(to_bytes(exported.into_body(), 100_000).await.unwrap(), export_bytes);

    std::fs::rename(moved, saved).unwrap();
    let restored = review_request(&router, "GET", &original, None).await;
    assert_eq!(restored.status(), StatusCode::OK);
    assert_eq!(to_bytes(restored.into_body(), 100_000).await.unwrap(), SAMPLE);
    assert_eq!(f.clips().len(), 1);
}
