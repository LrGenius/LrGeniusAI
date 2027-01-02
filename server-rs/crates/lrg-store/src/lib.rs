//! LanceDB-backed vector store replacing the embedded ChromaDB.
//!
//! Schema per photo table ([`TABLES`]; [`TEXT_EMBEDDING_TABLE`] has its own): `id: Utf8` (unique), `vector: FixedSizeList<Float32, D>`
//! (nullable — metadata-only photos store NULL instead of Chroma's zero-vector
//! hack), `metadata: Utf8` (JSON object, byte-compatible with the Chroma
//! metadata dict including `catalog_ids` as a JSON-list string and
//! `has_embedding`). Keeping metadata as one JSON column preserves exact API
//! parity; promoting hot fields to typed columns for filter pushdown is a
//! planned M6 optimization.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use futures::TryStreamExt;
// Arrow comes from lancedb's own re-export rather than a direct dependency, so
// the version is always the one lancedb was built against. Declaring arrow
// ourselves lets cargo pick a semver-incompatible major (arrow 59 while lancedb
// pins ^58), which puts two arrow trees in the build and breaks every type that
// crosses the lancedb boundary.
use lancedb::arrow::arrow_array::builder::{
    FixedSizeListBuilder, Float32Builder, ListBuilder, StringBuilder,
};
use lancedb::arrow::arrow_array::{
    Array, FixedSizeListArray, Float32Array, ListArray, RecordBatch, RecordBatchIterator,
    StringArray,
};
use lancedb::arrow::arrow_schema::{DataType, Field, Schema};
use lancedb::index::scalar::BTreeIndexBuilder;
use lancedb::index::Index;
use lancedb::query::{ExecutableQuery, QueryBase};
use lancedb::table::{CompactionOptions, Duration, OptimizeAction, OptimizeOptions};
use serde_json::{Map, Value};

pub mod cleanup;
mod key_filter;
pub mod meta;
pub mod migrate;
pub mod upgrade;

/// Table names match the Chroma collection names 1:1 so the migration and
/// the service layer share vocabulary.
pub const IMAGE_TABLE: &str = "image_embeddings";
pub const FACE_TABLE: &str = "face_embeddings";
pub const TRAINING_TABLE: &str = "edit_training";
/// BioCLIP 2 image embeddings, one row per photo keyed by `photo_id`.
///
/// Stored separately from the taxonomy *result* (which lives in the
/// IMAGE_TABLE metadata blob) so that swapping the pruned zero-shot head —
/// widening the taxa whitelist, moving to a newer checkpoint's head — can
/// re-classify the whole catalog from these vectors without re-running the
/// ViT-L/14 over every photo again.
pub const SPECIES_TABLE: &str = "species_embeddings";

pub const TABLES: [(&str, i32); 4] = [
    (IMAGE_TABLE, 1152),
    (FACE_TABLE, 512),
    (TRAINING_TABLE, 1152),
    (SPECIES_TABLE, 768),
];

/// Text-tower embeddings of the fixed prompts photos are scored against —
/// the CLIP-IQA sets, the organism gate in front of BioCLIP, the scene
/// probes — so a run reads them instead of loading the text tower to make
/// them again.
///
/// Not one of [`TABLES`], because nothing about it fits their shape: a row is
/// keyed by `(model_id, text)` rather than by a photo, nothing ever searches
/// it by vector, and `vector` is a variable-length list so that a model with
/// another dimension can share the table. `model_id` is a column of its own
/// for the same reason: rows of several models can sit side by side, and a
/// build only ever reads its own.
pub const TEXT_EMBEDDING_TABLE: &str = "text_embeddings";

/// Where the removed Vertex AI integration kept its embeddings. Nothing
/// reads or writes it any more; `Store::open` drops it from databases that
/// still carry one.
const RETIRED_VERTEX_TABLE: &str = "image_embeddings_vertex";

/// Chunk size for `id IN (...)` predicates, mirroring the Python
/// GET_IDS_CHUNK_SIZE rationale (bounded query size on large catalogs).
const GET_IDS_CHUNK_SIZE: usize = 1000;

/// Most bytes of row data (ids, vectors, metadata JSON) that one
/// `merge_insert` in [`Store::upsert`] takes in.
///
/// Once the `id` index covers a table, Lance runs `merge_insert` as a hash
/// join that first loads the entire input into memory, inside a fixed 150 MB
/// pool it cannot spill out of (lance-datafusion's
/// `DEFAULT_LANCE_MEM_POOL_SIZE_PER_PARTITION`). Face clustering writes every
/// face back in one `upsert`, and at about 2.5 KB a face (the 512-d vector is
/// 2 KB of it) a catalog with ~60,000 faces failed with "Resources exhausted
/// … HashJoinInput". Raising the pool through `LANCE_MEM_POOL_SIZE` would only
/// move that limit, so inputs are split instead, well under the pool because
/// the rest of the plan draws from it too.
const UPSERT_CHUNK_BYTES: usize = 32 * 1024 * 1024;

/// `LIKE` terms per `DELETE` in [`Store::delete_by_id_prefixes`]. Each term is
/// a pattern match, not an index lookup, so this stays well under
/// `GET_IDS_CHUNK_SIZE`.
const PREFIX_DELETE_CHUNK_SIZE: usize = 200;

/// How many write ops must pile up before the maintenance loop compacts.
///
/// LanceDB's own guidance ("compact after ~20+ write ops") assumes each
/// write op is a bulk load; ours is a single photo, so 25 meant compacting
/// roughly every twelve photos. Since compaction reads and rewrites every
/// fragment it selects, doing it that often turned indexing into a
/// continuous rewrite of the whole table — see `compaction_options` for
/// the other half of that story. At the observed ~4 photos/sec this
/// threshold lands compaction near the 30s maintenance tick instead.
pub const COMPACT_WRITE_THRESHOLD: u64 = 200;

/// Rows per fragment that compaction should aim for, and the point past
/// which a fragment is left alone.
///
/// This is the important one. Lance's default is 1,048,576 rows — far more
/// than any Lightroom catalog puts in one of our tables, so *every*
/// fragment always qualified as a compaction candidate and each run
/// re-read and rewrote the entire table. Work per run therefore grew with
/// the catalog while running every dozen photos, which is what kept RSS
/// climbing through a long indexing session. With a reachable target,
/// fragments get sealed and skipped, and each run only touches the small
/// uncompacted tail.
const TARGET_ROWS_PER_FRAGMENT: usize = 4096;

/// Version retention for the prune half of `optimize_all`. Every
/// `merge_insert` mints a dataset version, so a big indexing run leaves
/// thousands behind; LanceDB's default retention (7 days) means none of
/// them are reclaimable while the run is still going. Half an hour is well
/// past any in-flight read on a single-process desktop backend.
const PRUNE_OLDER_THAN_MINUTES: i64 = 30;

/// Cap for LanceDB's per-session index cache. Lance's own default is
/// **6 GiB** (`lance::dataset::DEFAULT_INDEX_CACHE_SIZE`), sized for
/// server deployments; we run alongside Lightroom on a user's desktop,
/// where a cache that big is indistinguishable from a leak — RSS just
/// climbs until the OS kills the process. The cache is a pure
/// speed/memory tradeoff (a miss re-reads the index from disk), and our
/// only index is the small scalar BTree on `id`, so a modest cap costs
/// almost nothing.
const INDEX_CACHE_BYTES: usize = 128 * 1024 * 1024;

/// Cap for LanceDB's per-session file-metadata cache (Lance's default is
/// 1 GiB). Same reasoning as `INDEX_CACHE_BYTES`; this one grows with the
/// number of data files, which a long indexing run mints constantly.
const METADATA_CACHE_BYTES: usize = 128 * 1024 * 1024;

fn cache_bytes_from_env(var: &str, default: usize) -> usize {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|mb| mb * 1024 * 1024)
        .unwrap_or(default)
}

fn compaction_options(target_rows: usize) -> CompactionOptions {
    CompactionOptions {
        target_rows_per_fragment: target_rows,
        ..Default::default()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("lancedb error: {0}")]
    Lance(#[from] lancedb::Error),
    #[error("arrow error: {0}")]
    Arrow(#[from] lancedb::arrow::arrow_schema::ArrowError),
    #[error("unknown table: {0}")]
    UnknownTable(String),
    #[error("dimension mismatch in {table}: expected {expected}, got {got} for id {id}")]
    DimensionMismatch {
        table: String,
        expected: i32,
        got: usize,
        id: String,
    },
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// What one `Store::optimize_all` pass actually did, aggregated over all
/// tables. Exists so the maintenance loop can log whether compaction is
/// doing bounded work (a handful of fragments per pass) or has regressed
/// to rewriting the whole catalog again.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OptimizeSummary {
    pub fragments_removed: usize,
    pub fragments_added: usize,
    pub old_versions_removed: usize,
    /// Bytes held by LanceDB's index + file-metadata caches afterwards.
    pub cache_bytes: u64,
}

/// One row of [`TEXT_EMBEDDING_TABLE`].
#[derive(Debug, Clone, PartialEq)]
pub struct TextEmbedding {
    /// The embedding function that produced `vector`, e.g.
    /// `lrg_ml::siglip::MODEL_ID`.
    pub model_id: String,
    pub text: String,
    pub vector: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoreRecord {
    pub id: String,
    /// None = metadata-only record (Chroma's zero-vector + has_embedding=False).
    pub vector: Option<Vec<f32>>,
    pub metadata: Map<String, Value>,
}

pub struct Store {
    conn: lancedb::Connection,
    /// The session whose caches `conn` uses — held so `session_bytes()`
    /// can report how much memory LanceDB's caches are currently holding.
    session: Arc<lancedb::Session>,
    /// Counts `upsert`/`append` calls since the last `optimize_all`. Each
    /// call mints a new fragment + dataset version regardless of how many
    /// rows it carries, so this is a proxy for how much unpruned/
    /// uncompacted state has piled up. Checked by the maintenance loop
    /// (`lrg-server::maintenance_loop` via `AppState::run_maintenance`)
    /// against `COMPACT_WRITE_THRESHOLD` — a purely wall-clock interval
    /// isn't enough on its own: a fast indexing run can mint thousands of
    /// fragments/versions well before the next tick, which is what let
    /// RSS climb unbounded (OOM around ~3600 photos) even with the
    /// interval-only version of this maintenance loop.
    write_ops: AtomicU64,
    /// Held for every write, and by [`Store::modify`] and
    /// [`Store::replace_by_id_prefix`] from the read to the write. LanceDB has
    /// no transaction spanning the two: without this, a row changed by another
    /// request in between would be put back to what it was.
    write_lock: Arc<tokio::sync::Mutex<()>>,
    /// Held by [`Store::optimize_all`]. Apart from `write_lock`, because
    /// compaction takes a while and LanceDB lets writes go on beside it.
    maintenance_lock: Arc<tokio::sync::Mutex<()>>,
}

fn table_dim(table: &str) -> Result<i32> {
    TABLES
        .iter()
        .find(|(name, _)| *name == table)
        .map(|(_, dim)| *dim)
        .ok_or_else(|| StoreError::UnknownTable(table.to_string()))
}

fn table_schema(dim: i32) -> Arc<Schema> {
    Arc::new(Schema::new(vec![
        Field::new("id", DataType::Utf8, false),
        Field::new(
            "vector",
            DataType::FixedSizeList(Arc::new(Field::new("item", DataType::Float32, true)), dim),
            true,
        ),
        Field::new("metadata", DataType::Utf8, true),
    ]))
}

fn text_embedding_schema() -> Arc<Schema> {
    Arc::new(Schema::new(vec![
        Field::new("model_id", DataType::Utf8, false),
        Field::new("text", DataType::Utf8, false),
        Field::new(
            "vector",
            DataType::List(Arc::new(Field::new("item", DataType::Float32, true))),
            false,
        ),
    ]))
}

fn text_embeddings_to_batch(rows: &[TextEmbedding]) -> Result<RecordBatch> {
    let mut model_ids = StringBuilder::new();
    let mut texts = StringBuilder::new();
    let mut vectors = ListBuilder::new(Float32Builder::new());
    for row in rows {
        model_ids.append_value(&row.model_id);
        texts.append_value(&row.text);
        vectors.values().append_slice(&row.vector);
        vectors.append(true);
    }
    Ok(RecordBatch::try_new(
        text_embedding_schema(),
        vec![
            Arc::new(model_ids.finish()),
            Arc::new(texts.finish()),
            Arc::new(vectors.finish()),
        ],
    )?)
}

fn batch_to_text_embeddings(batch: &RecordBatch) -> Vec<TextEmbedding> {
    let column = |name: &str| batch.column_by_name(name);
    let (Some(model_ids), Some(texts), Some(vectors)) = (
        column("model_id").and_then(|c| c.as_any().downcast_ref::<StringArray>()),
        column("text").and_then(|c| c.as_any().downcast_ref::<StringArray>()),
        column("vector").and_then(|c| c.as_any().downcast_ref::<ListArray>()),
    ) else {
        return Vec::new();
    };
    (0..batch.num_rows())
        .filter(|&row| !vectors.is_null(row))
        .filter_map(|row| {
            let values = vectors.value(row);
            let floats = values.as_any().downcast_ref::<Float32Array>()?;
            Some(TextEmbedding {
                model_id: model_ids.value(row).to_string(),
                text: texts.value(row).to_string(),
                vector: floats.values().to_vec(),
            })
        })
        .collect()
}

fn sql_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The `LIKE` predicate matching every id that starts with `prefix`, with the
/// prefix's own wildcards escaped so a literal `_` (which every FACE_TABLE id
/// contains) cannot match an arbitrary character.
///
/// Shared by the prefix read/delete pair so the two can never disagree about
/// what a prefix covers — a `get` that matched more rows than the following
/// `delete` would silently carry another photo's faces forward.
fn id_prefix_predicate(prefix: &str) -> String {
    let escaped = prefix
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
        .replace('\'', "''");
    format!("id LIKE '{escaped}%' ESCAPE '\\'")
}

fn records_to_batch(table: &str, records: &[StoreRecord]) -> Result<RecordBatch> {
    // An unlimited budget never closes a batch early, so this is the only one.
    Ok(records_to_batches(table, records, usize::MAX)?.swap_remove(0))
}

/// Builds `records` into batches of about `max_bytes` of row data each. A
/// batch is closed once it reaches the budget, so a record bigger than the
/// budget still gets a batch of its own. Always returns at least one batch.
fn records_to_batches(
    table: &str,
    records: &[StoreRecord],
    max_bytes: usize,
) -> Result<Vec<RecordBatch>> {
    let dim = table_dim(table)?;
    let vector_bytes = dim as usize * std::mem::size_of::<f32>();
    let mut ids = StringBuilder::new();
    let mut vectors = FixedSizeListBuilder::new(Float32Builder::new(), dim);
    let mut metadatas = StringBuilder::new();
    let mut batches = Vec::new();
    let mut rows = 0usize;

    for record in records {
        ids.append_value(&record.id);
        match &record.vector {
            Some(v) => {
                if v.len() != dim as usize {
                    return Err(StoreError::DimensionMismatch {
                        table: table.to_string(),
                        expected: dim,
                        got: v.len(),
                        id: record.id.clone(),
                    });
                }
                vectors.values().append_slice(v);
                vectors.append(true);
            }
            None => {
                vectors.values().append_nulls(dim as usize);
                vectors.append(false);
            }
        }
        metadatas.append_value(Value::Object(record.metadata.clone()).to_string());
        rows += 1;

        let bytes = ids.values_slice().len() + metadatas.values_slice().len() + rows * vector_bytes;
        if bytes >= max_bytes {
            batches.push(finish_batch(dim, &mut ids, &mut vectors, &mut metadatas)?);
            rows = 0;
        }
    }
    if rows > 0 || batches.is_empty() {
        batches.push(finish_batch(dim, &mut ids, &mut vectors, &mut metadatas)?);
    }
    Ok(batches)
}

/// Turns what the builders hold into a batch and leaves them empty for the next.
fn finish_batch(
    dim: i32,
    ids: &mut StringBuilder,
    vectors: &mut FixedSizeListBuilder<Float32Builder>,
    metadatas: &mut StringBuilder,
) -> Result<RecordBatch> {
    Ok(RecordBatch::try_new(
        table_schema(dim),
        vec![
            Arc::new(ids.finish()),
            Arc::new(vectors.finish()),
            Arc::new(metadatas.finish()),
        ],
    )?)
}

fn batch_to_records(batch: &RecordBatch) -> Vec<StoreRecord> {
    let ids = batch
        .column_by_name("id")
        .and_then(|c| c.as_any().downcast_ref::<StringArray>());
    let vectors = batch
        .column_by_name("vector")
        .and_then(|c| c.as_any().downcast_ref::<FixedSizeListArray>());
    let metadatas = batch
        .column_by_name("metadata")
        .and_then(|c| c.as_any().downcast_ref::<StringArray>());

    let Some(ids) = ids else { return Vec::new() };
    let mut out = Vec::with_capacity(ids.len());
    for row in 0..ids.len() {
        let vector = vectors.and_then(|va| {
            if va.is_null(row) {
                None
            } else {
                let values = va.value(row);
                values
                    .as_any()
                    .downcast_ref::<Float32Array>()
                    .map(|f| f.values().to_vec())
            }
        });
        let metadata = metadatas
            .filter(|m| !m.is_null(row))
            .and_then(|m| serde_json::from_str::<Value>(m.value(row)).ok())
            .and_then(|v| match v {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default();
        out.push(StoreRecord {
            id: ids.value(row).to_string(),
            vector,
            metadata,
        });
    }
    out
}

/// One batch of [`Store::for_each_row`]. Vectors are borrowed from the batch.
fn visit_batch<F>(batch: &RecordBatch, keys: &[&str], visit: &mut F)
where
    F: FnMut(&str, Option<&[f32]>, Map<String, Value>),
{
    let text = |name: &str| {
        batch
            .column_by_name(name)
            .and_then(|c| c.as_any().downcast_ref::<StringArray>())
    };
    let Some(ids) = text("id") else { return };
    let metadatas = text("metadata");
    let vectors = batch
        .column_by_name("vector")
        .and_then(|c| c.as_any().downcast_ref::<FixedSizeListArray>());
    let floats = vectors.and_then(|v| v.values().as_any().downcast_ref::<Float32Array>());
    for row in 0..ids.len() {
        let vector = vectors
            .zip(floats)
            .filter(|(v, _)| !v.is_null(row))
            .map(|(v, f)| {
                let start = v.value_offset(row) as usize;
                &f.values()[start..start + v.value_length() as usize]
            });
        let metadata = metadatas
            .filter(|m| !m.is_null(row))
            .map(|m| key_filter::parse(m.value(row), keys))
            .unwrap_or_default();
        visit(ids.value(row), vector, metadata);
    }
}

impl Store {
    /// Open (or create) the store at `root`, ensuring every table exists —
    /// the four [`TABLES`] and [`TEXT_EMBEDDING_TABLE`].
    pub async fn open(root: &Path) -> Result<Store> {
        // Explicit session: without one, lancedb builds a `Session::default()`
        // whose caches are capped at 6 GiB + 1 GiB. See `INDEX_CACHE_BYTES`.
        let session = Arc::new(lancedb::Session::new(
            cache_bytes_from_env("GENIUSAI_LANCE_INDEX_CACHE_MB", INDEX_CACHE_BYTES),
            cache_bytes_from_env("GENIUSAI_LANCE_METADATA_CACHE_MB", METADATA_CACHE_BYTES),
            Arc::new(lancedb::ObjectStoreRegistry::default()),
        ));
        let conn = lancedb::connect(&root.to_string_lossy())
            .session(session.clone())
            .execute()
            .await?;
        let existing = conn.table_names().execute().await?;
        // The one deliberate exception to "the server never deletes photo
        // data": these embeddings were only ever searchable through the
        // Vertex AI integration, which is gone, so they are dead weight
        // (1408 floats per photo). Best effort on purpose — a failed drop
        // leaves an unused table that costs disk space and nothing else,
        // which the user could not act on, so it is logged and opening goes
        // on rather than failing the whole database over it.
        if existing.iter().any(|t| t == RETIRED_VERTEX_TABLE) {
            match conn.drop_table(RETIRED_VERTEX_TABLE, &[]).await {
                Ok(()) => log::info!("Dropped the retired Vertex AI table {RETIRED_VERTEX_TABLE}"),
                Err(e) => log::warn!(
                    "Could not drop the retired Vertex AI table {RETIRED_VERTEX_TABLE}: {e}"
                ),
            }
        }
        for (name, dim) in TABLES {
            if !existing.iter().any(|t| t == name) {
                conn.create_empty_table(name, table_schema(dim))
                    .execute()
                    .await?;
            }
        }
        if !existing.iter().any(|t| t == TEXT_EMBEDDING_TABLE) {
            conn.create_empty_table(TEXT_EMBEDDING_TABLE, text_embedding_schema())
                .execute()
                .await?;
        }
        let store = Store {
            conn,
            session,
            write_ops: AtomicU64::new(0),
            write_lock: Arc::default(),
            maintenance_lock: Arc::default(),
        };
        store.ensure_id_indices().await?;
        Ok(store)
    }

    async fn table(&self, name: &str) -> Result<lancedb::Table> {
        if name != TEXT_EMBEDDING_TABLE {
            table_dim(name)?; // validate name
        }
        Ok(self.conn.open_table(name).execute().await?)
    }

    /// `upsert`'s `merge_insert` matches existing rows by scanning for the
    /// `id` key; without an index that's a full table scan on every single
    /// call. As a catalog grows, each subsequent per-photo upsert during a
    /// big indexing run gets more expensive than the last — a scalar index
    /// turns that into a lookup. Idempotent (skips tables that already have
    /// one), so re-binding an already-indexed catalog is a no-op.
    async fn ensure_id_indices(&self) -> Result<()> {
        for (name, _) in TABLES {
            let tbl = self.table(name).await?;
            let has_id_index = tbl
                .list_indices()
                .await?
                .iter()
                .any(|idx| idx.columns.iter().any(|c| c == "id"));
            if !has_id_index {
                tbl.create_index(&["id"], Index::BTree(BTreeIndexBuilder::default()))
                    .execute()
                    .await?;
            }
        }
        Ok(())
    }

    /// Compacts small fragments, folds new rows into the `id` index, and
    /// prunes old dataset versions on every table, then resets the
    /// `write_ops` counter. `merge_insert`/`add` each mint a new fragment +
    /// dataset version, so an indexing-heavy catalog accumulates both
    /// quickly. Called periodically from a background task (see
    /// `lrg-server`'s maintenance loop), not per-request — compaction
    /// scans and rewrites files, so it's too costly to run inline with
    /// every batch.
    ///
    /// This deliberately does not use `OptimizeAction::All`: that runs
    /// compaction with `CompactionOptions::default()`, whose 1M-row
    /// fragment target no Lightroom catalog reaches, so no fragment is
    /// ever considered "done" and every run rewrites the whole table.
    /// Spelling the three steps out lets us bound the compaction target
    /// and shorten version retention.
    pub async fn optimize_all(&self) -> Result<OptimizeSummary> {
        self.optimize_all_with_target(TARGET_ROWS_PER_FRAGMENT)
            .await
    }

    /// `optimize_all` with an explicit fragment target, so tests can
    /// exercise the seal-and-skip behaviour on a handful of rows instead
    /// of thousands.
    async fn optimize_all_with_target(&self, target_rows: usize) -> Result<OptimizeSummary> {
        let _maintenance = self.maintenance_lock.lock().await;
        let mut summary = OptimizeSummary::default();
        // The text table is written rarely, but each write still mints a
        // version, and pruning is the only thing that ever reclaims one.
        let names = TABLES
            .iter()
            .map(|(name, _)| *name)
            .chain([TEXT_EMBEDDING_TABLE]);
        for name in names {
            let tbl = self.table(name).await?;
            let compaction = tbl
                .optimize(OptimizeAction::Compact {
                    options: compaction_options(target_rows),
                    remap_options: None,
                })
                .await?;
            // Rows written since the last run aren't in the BTree yet;
            // without this they'd be found by a scan of the unindexed
            // tail, which is exactly what the index exists to avoid.
            tbl.optimize(OptimizeAction::Index(OptimizeOptions::default()))
                .await?;
            let prune = tbl
                .optimize(OptimizeAction::Prune {
                    older_than: Some(Duration::minutes(PRUNE_OLDER_THAN_MINUTES)),
                    delete_unverified: None,
                    error_if_tagged_old_versions: None,
                })
                .await?;
            if let Some(metrics) = &compaction.compaction {
                summary.fragments_removed += metrics.fragments_removed;
                summary.fragments_added += metrics.fragments_added;
            }
            if let Some(removal) = &prune.prune {
                summary.old_versions_removed += removal.old_versions as usize;
            }
            log::debug!(
                "LanceDB optimize({name}): compaction={:?} prune={:?}",
                compaction.compaction,
                prune.prune
            );
        }
        summary.cache_bytes = self.session_bytes();
        self.write_ops.store(0, Ordering::Relaxed);
        Ok(summary)
    }

    /// Keeps the files on disk as they are for as long as the result lives: no
    /// photo or face is written, nothing is compacted or pruned. For copying
    /// the store as files.
    pub async fn hold_still(&self) -> impl Send + 'static {
        let maintenance = Arc::clone(&self.maintenance_lock).lock_owned().await;
        let write = Arc::clone(&self.write_lock).lock_owned().await;
        (maintenance, write)
    }

    /// Number of `upsert`/`append` calls since the last successful
    /// `optimize_all` — see the `write_ops` field doc for why this exists.
    pub fn pending_write_ops(&self) -> u64 {
        self.write_ops.load(Ordering::Relaxed)
    }

    /// Bytes currently held by LanceDB's index + file-metadata caches.
    /// Walks the caches, so it's for diagnostics (`/v1/db/stats`, the
    /// maintenance log line) — not for a hot path.
    pub fn session_bytes(&self) -> u64 {
        self.session.size_bytes()
    }

    /// Insert-or-replace by id (Chroma add/update semantics).
    ///
    /// A large `records` is written in several `merge_insert`s (see
    /// [`UPSERT_CHUNK_BYTES`]), each a commit of its own: when one fails, the
    /// chunks before it have already been written.
    pub async fn upsert(&self, table: &str, records: &[StoreRecord]) -> Result<()> {
        let _write = self.write_lock.lock().await;
        self.upsert_in_chunks(table, records, UPSERT_CHUNK_BYTES)
            .await
    }

    /// Changes rows in one read-modify-write that no other write can come
    /// between. `change` gets each id with its current row (`None` when there
    /// is none) and returns the row to store, or `None` to leave it alone.
    /// Returns how many rows were written.
    ///
    /// A failed read is an error, never "no such row": taking it for one would
    /// replace the stored row, and lose whatever the caller did not know about.
    ///
    /// The rows are handled a thousand at a time, so a failure part-way leaves
    /// the earlier ones written.
    pub async fn modify<F>(&self, table: &str, ids: &[String], mut change: F) -> Result<usize>
    where
        F: FnMut(&str, Option<StoreRecord>) -> Option<StoreRecord> + Send,
    {
        let mut seen = std::collections::HashSet::new();
        let mut written = 0;
        for chunk in ids.chunks(GET_IDS_CHUNK_SIZE) {
            let _write = self.write_lock.lock().await;
            let mut current: std::collections::HashMap<String, StoreRecord> = self
                .get(table, chunk)
                .await?
                .into_iter()
                .map(|r| (r.id.clone(), r))
                .collect();
            let records: Vec<StoreRecord> = chunk
                .iter()
                .filter(|id| seen.insert(id.as_str()))
                .filter_map(|id| change(id, current.remove(id)))
                .collect();
            self.upsert_in_chunks(table, &records, UPSERT_CHUNK_BYTES)
                .await?;
            written += records.len();
        }
        Ok(written)
    }

    /// Replaces every row whose id starts with `prefix` with what `build`
    /// makes of the current ones. The new rows are written before the ones
    /// that are left over go, so a failure or a dropped request in between
    /// never leaves nothing.
    pub async fn replace_by_id_prefix<F>(&self, table: &str, prefix: &str, build: F) -> Result<()>
    where
        F: FnOnce(Vec<StoreRecord>) -> Vec<StoreRecord> + Send,
    {
        let _write = self.write_lock.lock().await;
        let previous = self.get_by_id_prefix(table, prefix).await?;
        let mut leftover: Vec<String> = previous.iter().map(|r| r.id.clone()).collect();
        let records = build(previous);
        leftover.retain(|id| !records.iter().any(|r| r.id == *id));
        self.upsert_in_chunks(table, &records, UPSERT_CHUNK_BYTES)
            .await?;
        self.delete_rows(table, &leftover).await
    }

    /// `upsert` with an explicit chunk budget, so tests can split a handful
    /// of rows instead of building 32 MB of them.
    async fn upsert_in_chunks(
        &self,
        table: &str,
        records: &[StoreRecord],
        max_bytes: usize,
    ) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let tbl = self.table(table).await?;
        for batch in records_to_batches(table, records, max_bytes)? {
            let schema = batch.schema();
            let reader = RecordBatchIterator::new([Ok(batch)], schema);
            let mut builder = tbl.merge_insert(&["id"]);
            builder
                .when_matched_update_all(None)
                .when_not_matched_insert_all();
            builder
                .execute(Box::new(reader)
                    as Box<dyn lancedb::arrow::arrow_array::RecordBatchReader + Send>)
                .await?;
            self.write_ops.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Fast path for bulk-loading into an empty table (migration).
    pub async fn append(&self, table: &str, records: &[StoreRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let batch = records_to_batch(table, records)?;
        let _write = self.write_lock.lock().await;
        let tbl = self.table(table).await?;
        tbl.add(batch).execute().await?;
        self.write_ops.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    pub async fn get(&self, table: &str, ids: &[String]) -> Result<Vec<StoreRecord>> {
        let tbl = self.table(table).await?;
        let mut out = Vec::new();
        for chunk in ids.chunks(GET_IDS_CHUNK_SIZE) {
            let list = chunk
                .iter()
                .map(|s| sql_quote(s))
                .collect::<Vec<_>>()
                .join(",");
            let batches: Vec<RecordBatch> = tbl
                .query()
                .only_if(format!("id IN ({list})"))
                .execute()
                .await?
                .try_collect()
                .await?;
            for batch in &batches {
                out.extend(batch_to_records(batch));
            }
        }
        Ok(out)
    }

    pub async fn delete(&self, table: &str, ids: &[String]) -> Result<()> {
        let _write = self.write_lock.lock().await;
        self.delete_rows(table, ids).await
    }

    async fn delete_rows(&self, table: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let tbl = self.table(table).await?;
        for chunk in ids.chunks(GET_IDS_CHUNK_SIZE) {
            let list = chunk
                .iter()
                .map(|s| sql_quote(s))
                .collect::<Vec<_>>()
                .join(",");
            tbl.delete(&format!("id IN ({list})")).await?;
        }
        Ok(())
    }

    /// Deletes every row whose `id` starts with `prefix` (a plain `DELETE
    /// ... WHERE id LIKE 'prefix%'`) without ever pulling the matched rows'
    /// `metadata` into the Rust process. Used to clear a photo's stale
    /// FACE_TABLE rows (ids are `{photo_id}_{n}`) before re-inserting fresh
    /// ones — the previous `scan_meta` + filter approach decoded every
    /// face's metadata blob (including its base64 thumbnail) for the whole
    /// table on every single indexed photo, which is what drove unbounded
    /// RSS growth on large face-indexing runs.
    pub async fn delete_by_id_prefix(&self, table: &str, prefix: &str) -> Result<()> {
        let _write = self.write_lock.lock().await;
        let tbl = self.table(table).await?;
        tbl.delete(&id_prefix_predicate(prefix)).await?;
        Ok(())
    }

    /// [`Store::delete_by_id_prefix`] for many prefixes at once, a few hundred
    /// per `DELETE`. Each `DELETE` mints a dataset version, so purging the
    /// faces of a thousand photos one prefix at a time would leave a thousand
    /// versions for the maintenance loop to prune.
    pub async fn delete_by_id_prefixes(&self, table: &str, prefixes: &[String]) -> Result<()> {
        if prefixes.is_empty() {
            return Ok(());
        }
        let _write = self.write_lock.lock().await;
        let tbl = self.table(table).await?;
        for chunk in prefixes.chunks(PREFIX_DELETE_CHUNK_SIZE) {
            let predicate = chunk
                .iter()
                .map(|p| format!("({})", id_prefix_predicate(p)))
                .collect::<Vec<_>>()
                .join(" OR ");
            tbl.delete(&predicate).await?;
        }
        Ok(())
    }

    /// Every row whose `id` starts with `prefix`, vectors included — the read
    /// counterpart of [`Store::delete_by_id_prefix`].
    ///
    /// Exists for the same reason that one does: reaching a single photo's
    /// FACE_TABLE rows must not cost a scan of the whole table, whose metadata
    /// carries a base64 thumbnail per face. Used before re-detecting a photo's
    /// faces, so the person assignments on the rows about to be replaced can be
    /// carried over instead of thrown away.
    pub async fn get_by_id_prefix(&self, table: &str, prefix: &str) -> Result<Vec<StoreRecord>> {
        let tbl = self.table(table).await?;
        let batches: Vec<RecordBatch> = tbl
            .query()
            .only_if(id_prefix_predicate(prefix))
            .execute()
            .await?
            .try_collect()
            .await?;
        let mut out = Vec::new();
        for batch in &batches {
            out.extend(batch_to_records(batch));
        }
        Ok(out)
    }

    /// [`Store::get_by_id_prefix`] for many prefixes at once, a few hundred per
    /// query: the face rows of every photo in a selection, for culling's key
    /// people, without a query per photo or a scan of the whole table.
    pub async fn get_by_id_prefixes(
        &self,
        table: &str,
        prefixes: &[String],
    ) -> Result<Vec<StoreRecord>> {
        if prefixes.is_empty() {
            return Ok(Vec::new());
        }
        let tbl = self.table(table).await?;
        let mut out = Vec::new();
        for chunk in prefixes.chunks(PREFIX_DELETE_CHUNK_SIZE) {
            let predicate = chunk
                .iter()
                .map(|p| format!("({})", id_prefix_predicate(p)))
                .collect::<Vec<_>>()
                .join(" OR ");
            let batches: Vec<RecordBatch> = tbl
                .query()
                .only_if(predicate)
                .execute()
                .await?
                .try_collect()
                .await?;
            for batch in &batches {
                out.extend(batch_to_records(batch));
            }
        }
        Ok(out)
    }

    /// Like `get`, but returns only id + metadata (no vector deserialization).
    pub async fn get_meta(
        &self,
        table: &str,
        ids: &[String],
    ) -> Result<Vec<(String, Map<String, Value>)>> {
        let tbl = self.table(table).await?;
        let mut out = Vec::new();
        for chunk in ids.chunks(GET_IDS_CHUNK_SIZE) {
            let list = chunk
                .iter()
                .map(|s| sql_quote(s))
                .collect::<Vec<_>>()
                .join(",");
            let batches: Vec<RecordBatch> = tbl
                .query()
                .only_if(format!("id IN ({list})"))
                .select(lancedb::query::Select::Columns(vec![
                    "id".to_string(),
                    "metadata".to_string(),
                ]))
                .execute()
                .await?
                .try_collect()
                .await?;
            for batch in &batches {
                for record in batch_to_records(batch) {
                    out.push((record.id, record.metadata));
                }
            }
        }
        Ok(out)
    }

    /// Every row's id, and nothing else — no vector, no metadata (so no
    /// base64 thumbnail decode on FACE_TABLE). For callers that only need
    /// id membership/existence, this is far cheaper than `scan_meta` on a
    /// table whose metadata blobs are large.
    pub async fn scan_ids(&self, table: &str) -> Result<Vec<String>> {
        let tbl = self.table(table).await?;
        let batches: Vec<RecordBatch> = tbl
            .query()
            .select(lancedb::query::Select::Columns(vec!["id".to_string()]))
            .execute()
            .await?
            .try_collect()
            .await?;
        let mut out = Vec::new();
        for batch in &batches {
            if let Some(ids) = batch
                .column_by_name("id")
                .and_then(|c| c.as_any().downcast_ref::<StringArray>())
            {
                for i in 0..ids.len() {
                    out.push(ids.value(i).to_string());
                }
            }
        }
        Ok(out)
    }

    /// Stream id + metadata for every row (no vectors), the workhorse behind
    /// get_all_image_ids / sync_cleanup / stats.
    pub async fn scan_meta(&self, table: &str) -> Result<Vec<(String, Map<String, Value>)>> {
        let tbl = self.table(table).await?;
        let batches: Vec<RecordBatch> = tbl
            .query()
            .select(lancedb::query::Select::Columns(vec![
                "id".to_string(),
                "metadata".to_string(),
            ]))
            .execute()
            .await?
            .try_collect()
            .await?;
        let mut out = Vec::new();
        for batch in &batches {
            for record in batch_to_records(batch) {
                out.push((record.id, record.metadata));
            }
        }
        Ok(out)
    }

    /// Full table scan including vectors — used by face clustering and
    /// face-similarity queries, both brute-force over what is normally a
    /// few hundred to a few thousand rows per catalog.
    pub async fn scan_all(&self, table: &str) -> Result<Vec<StoreRecord>> {
        let tbl = self.table(table).await?;
        let batches: Vec<RecordBatch> = tbl.query().execute().await?.try_collect().await?;
        let mut out = Vec::new();
        for batch in &batches {
            out.extend(batch_to_records(batch));
        }
        Ok(out)
    }

    /// Calls `visit` with every row's id, vector (when `with_vectors`) and the
    /// metadata fields named in `keys`, one batch in memory at a time.
    ///
    /// For a question asked of the whole table. `scan_all` and `scan_meta`
    /// build an owned copy of every row first — each vector, each field of
    /// each metadata object, for faces the base64 thumbnail as well — which
    /// costs several times the table's size in memory and most of the time.
    pub async fn for_each_row<F>(
        &self,
        table: &str,
        with_vectors: bool,
        keys: &[&str],
        mut visit: F,
    ) -> Result<()>
    where
        F: FnMut(&str, Option<&[f32]>, Map<String, Value>) + Send,
    {
        let mut columns = vec!["id".to_string(), "metadata".to_string()];
        if with_vectors {
            columns.push("vector".to_string());
        }
        let mut batches = self
            .table(table)
            .await?
            .query()
            .select(lancedb::query::Select::Columns(columns))
            .execute()
            .await?;
        while let Some(batch) = batches.try_next().await? {
            visit_batch(&batch, keys, &mut visit);
        }
        Ok(())
    }

    pub async fn count(&self, table: &str) -> Result<usize> {
        let tbl = self.table(table).await?;
        Ok(tbl.count_rows(None).await?)
    }

    /// The stored embeddings of whichever of `texts` have one under
    /// `model_id`. A text with no row is simply absent from the result, in no
    /// particular order — callers match on `text`.
    pub async fn get_text_embeddings(
        &self,
        model_id: &str,
        texts: &[String],
    ) -> Result<Vec<TextEmbedding>> {
        let tbl = self.table(TEXT_EMBEDDING_TABLE).await?;
        let mut out = Vec::new();
        for chunk in texts.chunks(GET_IDS_CHUNK_SIZE) {
            let list = chunk
                .iter()
                .map(|s| sql_quote(s))
                .collect::<Vec<_>>()
                .join(",");
            let batches: Vec<RecordBatch> = tbl
                .query()
                .only_if(format!(
                    "model_id = {} AND text IN ({list})",
                    sql_quote(model_id)
                ))
                .execute()
                .await?
                .try_collect()
                .await?;
            for batch in &batches {
                out.extend(batch_to_text_embeddings(batch));
            }
        }
        Ok(out)
    }

    /// Deletes the rows of `model_id` whose text is not one of `texts`.
    pub async fn retain_text_embeddings(&self, model_id: &str, texts: &[String]) -> Result<()> {
        let mut predicate = format!("model_id = {}", sql_quote(model_id));
        if !texts.is_empty() {
            let list: Vec<String> = texts.iter().map(|s| sql_quote(s)).collect();
            predicate += &format!(" AND text NOT IN ({})", list.join(","));
        }
        let _write = self.write_lock.lock().await;
        let tbl = self.table(TEXT_EMBEDDING_TABLE).await?;
        tbl.delete(&predicate).await?;
        Ok(())
    }

    /// Insert-or-replace by `(model_id, text)`.
    pub async fn put_text_embeddings(&self, rows: &[TextEmbedding]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let batch = text_embeddings_to_batch(rows)?;
        let schema = batch.schema();
        let reader = RecordBatchIterator::new([Ok(batch)], schema);
        let tbl = self.table(TEXT_EMBEDDING_TABLE).await?;
        let mut builder = tbl.merge_insert(&["model_id", "text"]);
        builder
            .when_matched_update_all(None)
            .when_not_matched_insert_all();
        builder
            .execute(
                Box::new(reader) as Box<dyn lancedb::arrow::arrow_array::RecordBatchReader + Send>
            )
            .await?;
        self.write_ops.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(id: &str, vector: Option<Vec<f32>>, extra: Value) -> StoreRecord {
        let mut metadata = Map::new();
        metadata.insert("photo_id".into(), json!(id));
        if let Value::Object(map) = extra {
            metadata.extend(map);
        }
        StoreRecord {
            id: id.to_string(),
            vector,
            metadata,
        }
    }

    fn text_row(model_id: &str, text: &str, vector: Vec<f32>) -> TextEmbedding {
        TextEmbedding {
            model_id: model_id.to_string(),
            text: text.to_string(),
            vector,
        }
    }

    #[tokio::test]
    async fn text_embeddings_round_trip_per_model() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        store
            .put_text_embeddings(&[
                text_row("model-a", "a good photo.", vec![0.1, 0.2, 0.3]),
                // Another model with another dimension, in the same table.
                text_row("model-b", "a good photo.", vec![0.4, 0.5]),
                text_row("model-a", "it's a quote", vec![0.6, 0.7, 0.8]),
            ])
            .await
            .unwrap();

        let mut got = store
            .get_text_embeddings(
                "model-a",
                &[
                    "a good photo.".into(),
                    "it's a quote".into(),
                    "never stored".into(),
                ],
            )
            .await
            .unwrap();
        got.sort_by(|a, b| a.text.cmp(&b.text));
        assert_eq!(
            got,
            vec![
                text_row("model-a", "a good photo.", vec![0.1, 0.2, 0.3]),
                text_row("model-a", "it's a quote", vec![0.6, 0.7, 0.8]),
            ]
        );

        let other = store
            .get_text_embeddings("model-b", &["a good photo.".into()])
            .await
            .unwrap();
        assert_eq!(
            other,
            vec![text_row("model-b", "a good photo.", vec![0.4, 0.5])]
        );
    }

    /// Re-writing a `(model_id, text)` pair replaces its vector rather than
    /// adding a second row, and the rows survive reopening the store.
    #[tokio::test]
    async fn text_embeddings_replace_by_model_and_text_and_persist() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir.path()).await.unwrap();
            store
                .put_text_embeddings(&[text_row("m", "t", vec![1.0, 0.0])])
                .await
                .unwrap();
            store
                .put_text_embeddings(&[text_row("m", "t", vec![0.0, 1.0])])
                .await
                .unwrap();
            assert_eq!(store.count(TEXT_EMBEDDING_TABLE).await.unwrap(), 1);
        }
        let store = Store::open(dir.path()).await.unwrap();
        let got = store.get_text_embeddings("m", &["t".into()]).await.unwrap();
        assert_eq!(got, vec![text_row("m", "t", vec![0.0, 1.0])]);
        // And maintenance covers the table without tripping over its schema.
        store.optimize_all().await.unwrap();
    }

    #[tokio::test]
    async fn roundtrip_upsert_get_delete() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();

        let v: Vec<f32> = (0..512).map(|i| i as f32 * 0.5).collect();
        let records = vec![
            record("face_a", Some(v.clone()), json!({"det_score": 0.9})),
            record("face_b", None, json!({"has_embedding": false})),
        ];
        store.upsert(FACE_TABLE, &records).await.unwrap();

        let got = store
            .get(
                FACE_TABLE,
                &["face_a".into(), "face_b".into(), "missing".into()],
            )
            .await
            .unwrap();
        assert_eq!(got.len(), 2);
        let a = got.iter().find(|r| r.id == "face_a").unwrap();
        assert_eq!(a.vector.as_ref().unwrap(), &v);
        assert_eq!(a.metadata["det_score"], json!(0.9));
        let b = got.iter().find(|r| r.id == "face_b").unwrap();
        assert!(
            b.vector.is_none(),
            "metadata-only record must have NULL vector"
        );

        // Upsert replaces in place.
        store
            .upsert(
                FACE_TABLE,
                &[record("face_a", Some(v.clone()), json!({"det_score": 0.1}))],
            )
            .await
            .unwrap();
        assert_eq!(store.count(FACE_TABLE).await.unwrap(), 2);
        let got = store.get(FACE_TABLE, &["face_a".into()]).await.unwrap();
        assert_eq!(got[0].metadata["det_score"], json!(0.1));

        store.delete(FACE_TABLE, &["face_a".into()]).await.unwrap();
        assert_eq!(store.count(FACE_TABLE).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn open_drops_the_retired_vertex_table() {
        let dir = tempfile::tempdir().unwrap();
        {
            // A database written before Vertex AI was removed.
            let conn = lancedb::connect(&dir.path().to_string_lossy())
                .execute()
                .await
                .unwrap();
            conn.create_empty_table(RETIRED_VERTEX_TABLE, table_schema(1408))
                .execute()
                .await
                .unwrap();
        }

        let store = Store::open(dir.path()).await.unwrap();

        let names = store.conn.table_names().execute().await.unwrap();
        assert!(!names.iter().any(|t| t == RETIRED_VERTEX_TABLE));
        for (name, _) in TABLES {
            assert!(names.iter().any(|t| t == name), "{name} missing");
        }
        // Dropped, not just unlisted: the space comes back.
        assert!(!dir
            .path()
            .join(format!("{RETIRED_VERTEX_TABLE}.lance"))
            .exists());
    }

    #[tokio::test]
    async fn write_ops_counts_calls_not_rows_and_resets_on_optimize() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.pending_write_ops(), 0);

        // One append call carrying many rows still counts as a single
        // write op — fragments are minted per call, not per row.
        let records: Vec<StoreRecord> = (0..10)
            .map(|i| record(&format!("p{i}"), Some(vec![0.0; 1152]), json!({})))
            .collect();
        store.append(IMAGE_TABLE, &records).await.unwrap();
        assert_eq!(store.pending_write_ops(), 1);

        for i in 0..5 {
            store
                .upsert(
                    IMAGE_TABLE,
                    &[record(&format!("q{i}"), Some(vec![0.0; 1152]), json!({}))],
                )
                .await
                .unwrap();
        }
        assert_eq!(store.pending_write_ops(), 6);

        store.optimize_all().await.unwrap();
        assert_eq!(store.pending_write_ops(), 0);
    }

    /// Simulates a slow indexing run at a given fragment target: seed the
    /// table with `rows` single-row appends (what per-photo indexing
    /// actually produces), then alternate "three more photos, one
    /// maintenance pass" a few times to reach steady state. Returns how
    /// many fragments the table ends up split across.
    async fn fragments_after_indexing_run(target_rows: usize, rows: usize) -> usize {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let mut next_id = 0;
        let append = async |n: usize, next_id: &mut usize| {
            for _ in 0..n {
                store
                    .append(
                        FACE_TABLE,
                        &[record(
                            &format!("f{next_id}"),
                            Some(vec![0.0; 512]),
                            json!({}),
                        )],
                    )
                    .await
                    .unwrap();
                *next_id += 1;
            }
        };

        append(rows, &mut next_id).await;
        store.optimize_all_with_target(target_rows).await.unwrap();
        for _ in 0..3 {
            append(3, &mut next_id).await;
            store.optimize_all_with_target(target_rows).await.unwrap();
        }
        assert_eq!(store.count(FACE_TABLE).await.unwrap(), next_id);
        store
            .table(FACE_TABLE)
            .await
            .unwrap()
            .stats()
            .await
            .unwrap()
            .fragment_stats
            .num_fragments
    }

    /// Guards the fix for the indexing memory blowup: compaction must
    /// leave already-compacted fragments alone.
    ///
    /// Lance's default fragment target is 1,048,576 rows. No Lightroom
    /// catalog puts that many rows in one of our tables, so under the
    /// default *every* fragment stayed a compaction candidate forever and
    /// each maintenance pass re-read and rewrote the entire table — work
    /// that grew with the catalog, ran every dozen photos, and drove RSS
    /// up until the OS killed the process.
    ///
    /// How many fragments the table ends up split across is the visible
    /// proxy: sealed fragments survive a pass, so with a reachable target
    /// their number tracks the row count, while under the default target
    /// the table is repeatedly collapsed back into a single fragment —
    /// which is only possible by re-reading and rewriting all of it.
    #[tokio::test]
    async fn compaction_leaves_sealed_fragments_alone() {
        // Sealing at 4 rows: ~24 rows have to live in several fragments,
        // and each maintenance pass leaves the full ones alone.
        let bounded = fragments_after_indexing_run(4, 24).await;
        assert!(
            bounded >= 6,
            "with a reachable fragment target, sealed fragments should \
             survive each pass; found only {bounded} fragment(s), meaning \
             compaction is still rewriting everything"
        );

        // Same run at Lance's default target: nothing ever reaches it, so
        // every pass folds the accumulated data back into one fragment.
        // That repeated re-reading of already-compacted data is what
        // scaled with catalog size and blew up memory.
        let default = fragments_after_indexing_run(1024 * 1024, 24).await;
        assert!(
            default < bounded,
            "sanity check on the unfixed behaviour: the default target \
             should keep collapsing the table (got {default} fragment(s) \
             vs {bounded}) — if it no longer does, the bounded target above \
             is not what makes the difference"
        );
    }

    #[tokio::test]
    async fn scan_meta_returns_all_rows_without_vectors() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let records: Vec<StoreRecord> = (0..25)
            .map(|i| {
                record(
                    &format!("p{i}"),
                    Some(vec![0.0; 1152]),
                    json!({"catalog_ids": "[\"cat_1\"]", "n": i}),
                )
            })
            .collect();
        store.append(IMAGE_TABLE, &records).await.unwrap();

        let rows = store.scan_meta(IMAGE_TABLE).await.unwrap();
        assert_eq!(rows.len(), 25);
        assert!(rows
            .iter()
            .all(|(_, m)| m["catalog_ids"] == json!("[\"cat_1\"]")));

        let mut ids = store.scan_ids(IMAGE_TABLE).await.unwrap();
        ids.sort();
        let mut expected: Vec<String> = (0..25).map(|i| format!("p{i}")).collect();
        expected.sort();
        assert_eq!(ids, expected);
    }

    #[tokio::test]
    async fn ids_with_quotes_are_escaped() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let odd_id = "photo'; DROP TABLE x --";
        store
            .upsert(IMAGE_TABLE, &[record(odd_id, None, json!({}))])
            .await
            .unwrap();
        let got = store.get(IMAGE_TABLE, &[odd_id.into()]).await.unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, odd_id);
        store.delete(IMAGE_TABLE, &[odd_id.into()]).await.unwrap();
        assert_eq!(store.count(IMAGE_TABLE).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn delete_by_id_prefix_matches_only_the_prefix_and_treats_underscore_literally() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        // "photo_1" as a photo_id, plus a real face id under it, a
        // lookalike face id under "photo_10" (must NOT be caught by the
        // "photo_1_" prefix), and an unrelated row.
        store
            .append(
                FACE_TABLE,
                &[
                    record(
                        "photo_1_0",
                        Some(vec![0.0; 512]),
                        json!({"photo_id": "photo_1"}),
                    ),
                    record(
                        "photo_1_1",
                        Some(vec![0.0; 512]),
                        json!({"photo_id": "photo_1"}),
                    ),
                    record(
                        "photo_10_0",
                        Some(vec![0.0; 512]),
                        json!({"photo_id": "photo_10"}),
                    ),
                    record(
                        "other_0",
                        Some(vec![0.0; 512]),
                        json!({"photo_id": "other"}),
                    ),
                ],
            )
            .await
            .unwrap();

        store
            .delete_by_id_prefix(FACE_TABLE, "photo_1_")
            .await
            .unwrap();

        let remaining: Vec<String> = store
            .scan_meta(FACE_TABLE)
            .await
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.contains(&"photo_10_0".to_string()));
        assert!(remaining.contains(&"other_0".to_string()));
    }

    /// The batched form covers exactly what the single form covers, per
    /// prefix, across more prefixes than fit in one `DELETE`.
    #[tokio::test]
    async fn delete_by_id_prefixes_matches_each_prefix_across_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let photos = PREFIX_DELETE_CHUNK_SIZE + 3;
        let mut rows: Vec<StoreRecord> = (0..photos)
            .map(|i| {
                record(
                    &format!("p{i}_0"),
                    Some(vec![0.0; 512]),
                    json!({"photo_id": format!("p{i}")}),
                )
            })
            .collect();
        // "p1_" must not reach "p10_0" (whose prefix is "p10_"), and an
        // unlisted photo keeps its face.
        rows.push(record("keep_0", Some(vec![0.0; 512]), json!({})));
        store.append(FACE_TABLE, &rows).await.unwrap();

        let prefixes: Vec<String> = (0..photos)
            .filter(|i| *i != 10)
            .map(|i| format!("p{i}_"))
            .collect();
        store
            .delete_by_id_prefixes(FACE_TABLE, &prefixes)
            .await
            .unwrap();

        let mut remaining = store.scan_ids(FACE_TABLE).await.unwrap();
        remaining.sort();
        assert_eq!(remaining, vec!["keep_0".to_string(), "p10_0".to_string()]);
        // An empty list is a no-op, not a `DELETE` with no predicate.
        store.delete_by_id_prefixes(FACE_TABLE, &[]).await.unwrap();
        assert_eq!(store.count(FACE_TABLE).await.unwrap(), 2);
    }

    /// `modify` hands over the row as stored, creates the ones it is asked to
    /// and leaves alone those the closure returns `None` for.
    #[tokio::test]
    async fn modify_changes_creates_and_skips_rows() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        store
            .append(
                FACE_TABLE,
                &[
                    record("a", Some(vec![1.0; 512]), json!({"name": "Anna", "n": 1})),
                    record("b", Some(vec![1.0; 512]), json!({"n": 1})),
                ],
            )
            .await
            .unwrap();
        let ids = ["a", "b", "c", "a"].map(String::from);
        let written = store
            .modify(FACE_TABLE, &ids, |id, row| match id {
                "b" => None,
                _ => {
                    let mut row =
                        row.unwrap_or_else(|| record(id, Some(vec![0.0; 512]), json!({})));
                    row.metadata.insert("n".into(), json!(2));
                    Some(row)
                }
            })
            .await
            .unwrap();
        assert_eq!(written, 2);
        let a = &store.get(FACE_TABLE, &ids[..1]).await.unwrap()[0];
        assert_eq!(a.metadata["name"], json!("Anna"));
        assert_eq!(a.metadata["n"], json!(2));
        let b = &store.get(FACE_TABLE, &ids[1..2]).await.unwrap()[0];
        assert_eq!(b.metadata["n"], json!(1));
        assert_eq!(store.count(FACE_TABLE).await.unwrap(), 3);
    }

    /// Two requests changing the same row must both be in it afterwards.
    #[tokio::test]
    async fn concurrent_modifies_lose_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let ids = ["a".to_string()];
        let set = |key: &'static str| {
            store.modify(FACE_TABLE, &ids, move |id, row| {
                let mut row = row.unwrap_or_else(|| record(id, Some(vec![0.0; 512]), json!({})));
                row.metadata.insert(key.into(), json!(true));
                Some(row)
            })
        };
        let (x, y) = tokio::join!(set("x"), set("y"));
        x.unwrap();
        y.unwrap();
        let row = &store.get(FACE_TABLE, &ids).await.unwrap()[0];
        assert!(row.metadata.contains_key("x") && row.metadata.contains_key("y"));
    }

    #[tokio::test]
    async fn replace_by_id_prefix_sees_the_old_rows_and_drops_the_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let row = |id: &str| record(id, Some(vec![0.0; 512]), json!({}));
        store
            .append(FACE_TABLE, &[row("p1_0"), row("p1_1"), row("p10_0")])
            .await
            .unwrap();
        let mut seen = 0;
        store
            .replace_by_id_prefix(FACE_TABLE, "p1_", |old| {
                seen = old.len();
                vec![row("p1_0")]
            })
            .await
            .unwrap();
        assert_eq!(seen, 2);
        let mut left = store.scan_ids(FACE_TABLE).await.unwrap();
        left.sort();
        assert_eq!(left, ["p10_0", "p1_0"]);
    }

    /// The read side has to cover exactly the rows the delete side clears —
    /// a `get` that reached further would carry another photo's person
    /// assignments onto this photo's faces.
    #[tokio::test]
    async fn get_by_id_prefix_matches_the_same_rows_as_the_delete() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        store
            .append(
                FACE_TABLE,
                &[
                    record(
                        "photo_1_0",
                        Some(vec![1.0; 512]),
                        json!({"person_id": "person_3"}),
                    ),
                    record(
                        "photo_10_0",
                        Some(vec![0.0; 512]),
                        json!({"person_id": "person_9"}),
                    ),
                    record("other_0", Some(vec![0.0; 512]), json!({})),
                ],
            )
            .await
            .unwrap();

        let got = store
            .get_by_id_prefix(FACE_TABLE, "photo_1_")
            .await
            .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "photo_1_0");
        assert_eq!(
            got[0].metadata.get("person_id").and_then(Value::as_str),
            Some("person_3")
        );
        assert!(got[0].vector.is_some(), "the embedding has to come along");
    }

    /// The batched read covers each prefix exactly, across more prefixes than
    /// fit in one query, and reaches no other photo's rows.
    #[tokio::test]
    async fn get_by_id_prefixes_reads_each_photo_across_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let photos = PREFIX_DELETE_CHUNK_SIZE + 3;
        let mut rows: Vec<StoreRecord> = (0..photos)
            .map(|i| {
                record(
                    &format!("p{i}_0"),
                    Some(vec![0.0; 512]),
                    json!({"photo_id": format!("p{i}")}),
                )
            })
            .collect();
        rows.push(record("p1x_0", Some(vec![0.0; 512]), json!({})));
        store.append(FACE_TABLE, &rows).await.unwrap();

        let prefixes: Vec<String> = (0..photos).map(|i| format!("p{i}_")).collect();
        let got = store
            .get_by_id_prefixes(FACE_TABLE, &prefixes)
            .await
            .unwrap();
        assert_eq!(got.len(), photos);
        assert!(got.iter().all(|r| r.id != "p1x_0"));
        assert!(store
            .get_by_id_prefixes(FACE_TABLE, &[])
            .await
            .unwrap()
            .is_empty());
    }

    fn face_rows(n: usize, person: &str) -> Vec<StoreRecord> {
        (0..n)
            .map(|i| {
                record(
                    &format!("photo-{i:06}_face_0"),
                    Some(vec![0.01; 512]),
                    json!({"person_id": person, "padding": "x".repeat(300)}),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn upsert_splits_large_input_and_writes_every_row() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        store
            .append(FACE_TABLE, &face_rows(10, "person_1"))
            .await
            .unwrap();
        store.optimize_all().await.unwrap();

        // Rows 0-9 exist and are updated, 10-24 are new. A 2.3 KB face
        // against a 5 KB budget closes a batch every third row.
        let rows = face_rows(25, "person_2");
        assert_eq!(
            records_to_batches(FACE_TABLE, &rows, 5_000).unwrap().len(),
            9
        );
        store
            .upsert_in_chunks(FACE_TABLE, &rows, 5_000)
            .await
            .unwrap();

        assert_eq!(store.pending_write_ops(), 9, "one commit per chunk");
        let all = store.scan_all(FACE_TABLE).await.unwrap();
        assert_eq!(all.len(), 25);
        assert!(all
            .iter()
            .all(|r| r.metadata.get("person_id") == Some(&json!("person_2"))));
    }

    #[test]
    fn records_to_batches_gives_an_oversized_record_its_own_batch() {
        let rows = face_rows(3, "person_1");
        let batches = records_to_batches(FACE_TABLE, &rows, 1).unwrap();
        assert_eq!(
            batches
                .iter()
                .map(RecordBatch::num_rows)
                .collect::<Vec<_>>(),
            vec![1, 1, 1]
        );
        // An empty input still yields the (empty) batch `append` relies on.
        assert_eq!(records_to_batches(FACE_TABLE, &[], 1).unwrap().len(), 1);
    }

    /// The failure this guards against: clustering writes every face back in
    /// one `upsert`, and once the `id` index covers the table Lance's merge
    /// loaded all of it into a 150 MB pool. 70,000 faces asked for 172 MB.
    #[tokio::test]
    #[ignore = "builds ~170 MB of faces; run with --ignored"]
    async fn upsert_of_every_face_in_a_large_catalog_fits_lances_memory_pool() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let rows = face_rows(70_000, "person_unassigned");
        store.append(FACE_TABLE, &rows).await.unwrap();
        // Brings the rows under the `id` index, which is what routes
        // `merge_insert` through the capped hash join.
        store.optimize_all().await.unwrap();
        store.upsert(FACE_TABLE, &rows).await.unwrap();
    }

    /// `for_each_row` sees the same rows, vectors and values as `scan_all`,
    /// across several fragments, with only the named fields.
    #[tokio::test]
    async fn for_each_row_matches_scan_all() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        for i in 0..5 {
            let Value::Object(metadata) =
                serde_json::json!({"title": format!("t{i}"), "nested": {"title": 1}, "n": i})
            else {
                unreachable!()
            };
            let vector = (i != 2).then(|| (0..1152).map(|d| (i * 10_000 + d) as f32).collect());
            store
                .append(
                    IMAGE_TABLE,
                    &[StoreRecord {
                        id: format!("p{i}"),
                        vector,
                        metadata,
                    }],
                )
                .await
                .unwrap();
        }
        let mut expected = store.scan_all(IMAGE_TABLE).await.unwrap();
        for with_vectors in [true, false] {
            let mut got = Vec::new();
            store
                .for_each_row(IMAGE_TABLE, with_vectors, &["title"], |id, vector, m| {
                    got.push(StoreRecord {
                        id: id.to_string(),
                        vector: vector.map(<[f32]>::to_vec),
                        metadata: m,
                    })
                })
                .await
                .unwrap();
            for row in &mut expected {
                row.metadata.retain(|key, _| key == "title");
                row.vector = row.vector.take().filter(|_| with_vectors);
            }
            got.sort_by(|a, b| a.id.cmp(&b.id));
            expected.sort_by(|a, b| a.id.cmp(&b.id));
            assert_eq!(got, expected);
        }
    }
}
