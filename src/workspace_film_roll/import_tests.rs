use super::*;
use axum::{Router, body::Body, routing::post};
use std::sync::Arc;

struct Fixture {
    app: App,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("film-roll-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let db = Connection::open_in_memory().unwrap();
        crate::init(&db).unwrap();
        init(&db).unwrap();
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
