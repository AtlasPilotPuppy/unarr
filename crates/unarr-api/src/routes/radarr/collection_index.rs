//! `GET /collection`'s answer kept ready, built again when a row it is
//! made of was written.
//!
//! At 2,000 movies most of the answer's time went into the folder of each
//! movie a collection names (the naming format's tokens, the scene-name
//! patterns of `CleanTitle`) and into reading the metadata rows (issue #10,
//! section 4). None of it changes between two writes, and nothing of the
//! answer depends on the clock or the disk (its covers are the metadata
//! server's), so the answer is kept whole: a write to `collections`,
//! `movie_metadata` (the members), `movies` (which are in the library),
//! `import_exclusions` or `naming_config` (the folders) builds it again,
//! as does a write the database thread cannot tell (`Changes::all`).

use std::sync::Arc;

use axum::body::Bytes;
use unarr_core::db::Watcher;

use crate::state::AppState;

/// The tables the answer reads.
pub const TABLES: &[&str] = &[
    "collections",
    "movie_metadata",
    "movies",
    "import_exclusions",
    "naming_config",
];

/// The cache, made on the first `GET /collection`.
pub struct CollectionIndex {
    watcher: Arc<Watcher>,
    ready: Arc<tokio::sync::Mutex<Option<Bytes>>>,
}

impl CollectionIndex {
    pub fn new(state: &AppState) -> CollectionIndex {
        CollectionIndex {
            watcher: state.db().watch(TABLES),
            ready: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }
}

/// `GET /collection`, every collection: the answer's bytes.
pub async fn answer(state: &AppState) -> anyhow::Result<Bytes> {
    let index = state.collection_index();
    let (ready, watcher) = (index.ready.clone(), index.watcher.clone());
    let state = state.clone();
    // Not cancelled with the request: the changes taken from the watcher
    // must reach the answer, or a later one would miss them.
    tokio::spawn(async move {
        let mut ready = ready.lock_owned().await;
        let kept = ready.is_some();
        let read = state
            .db()
            .call(move |conn| {
                if watcher.take().is_empty() && kept {
                    return Ok(None);
                }
                super::movies::read_collections(conn).map(Some)
            })
            .await;
        let all = match read {
            Ok(None) => return Ok(ready.clone().expect("kept")),
            Ok(Some(all)) => all,
            Err(e) => {
                // What was taken is lost with the error: start again.
                *ready = None;
                return Err(e);
            }
        };
        let built = crate::blocking::run(move || {
            let values = super::movies::collection_resources(&all, None);
            Bytes::from(serde_json::to_vec(&values).expect("a JSON value serialises"))
        })
        .await;
        match built {
            Ok(body) => {
                *ready = Some(body.clone());
                Ok(body)
            }
            Err(e) => {
                *ready = None;
                Err(e)
            }
        }
    })
    .await?
}
