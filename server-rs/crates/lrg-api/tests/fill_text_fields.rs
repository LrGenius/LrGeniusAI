//! Filling the text fields a photo lacks, end to end: the check that reports
//! the gaps, the indexing routes that generate them against a fake model
//! server, and what the plugin reads back.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use http_body_util::BodyExt;
use lrg_api::state::{AppState, ModelAssetPaths};
use lrg_store::{StoreRecord, IMAGE_TABLE};
use serde_json::{json, Map, Value};
use tower::ServiceExt;

const PHOTO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/astronaut.jpg");

/// The fields each request to the model asked for.
type Asked = Arc<Mutex<Vec<Vec<String>>>>;

/// Answers every field, whatever was asked: a model may volunteer one, and
/// that must not replace text the photo already has.
async fn chat(State(asked): State<Asked>, Json(body): Json<Value>) -> Json<Value> {
    let mut fields: Vec<String> = body["response_format"]["json_schema"]["schema"]["properties"]
        .as_object()
        .map(|p| p.keys().cloned().collect())
        .unwrap_or_default();
    fields.sort();
    asked.lock().unwrap().push(fields);
    let answer = json!({
        "title": "New title",
        "caption": "New caption",
        "alt_text": "New alt text",
        "keywords": ["new keyword"],
    });
    Json(json!({
        "choices": [{"finish_reason": "stop", "message": {"content": answer.to_string()}}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5},
    }))
}

struct Fixture {
    app: Router,
    asked: Asked,
    model_server: String,
    db: String,
    _dir: tempfile::TempDir,
}

impl Fixture {
    /// A bound index holding one photo per `(id, stored text)`.
    async fn new(photos: &[(&str, Value)]) -> Self {
        let asked = Asked::default();
        let fake = Router::new()
            .route("/v1/chat/completions", post(chat))
            .with_state(asked.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let model_server = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
        tokio::spawn(async move { axum::serve(listener, fake).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lrgenius.db").to_str().unwrap().to_string();
        let state = Arc::new(AppState::with_model_paths(
            None,
            false,
            no_models(&dir.path().join("no-models")),
        ));
        state.ensure_db_path(&db).await.unwrap();
        let rows: Vec<StoreRecord> = photos
            .iter()
            .map(|(id, text)| {
                let mut metadata: Map<String, Value> = text.as_object().unwrap().clone();
                metadata.insert("photo_id".into(), json!(id));
                metadata.insert("catalog_ids".into(), json!(["cat-1"]));
                // Without it every task counts the photo as outstanding.
                metadata.insert("cull_phash".into(), json!("abcd0123abcd0123"));
                StoreRecord {
                    id: id.to_string(),
                    vector: None,
                    metadata,
                }
            })
            .collect();
        state
            .store()
            .unwrap()
            .upsert(IMAGE_TABLE, &rows)
            .await
            .unwrap();
        Self {
            app: lrg_api::build_router(state),
            asked,
            model_server,
            db,
            _dir: dir,
        }
    }

    async fn post(&self, uri: &str, mut body: Value) -> (StatusCode, Value) {
        body["db_path"] = json!(self.db);
        self.send(uri, "application/json", body.to_string().into_bytes())
            .await
    }

    async fn send(&self, uri: &str, content_type: &str, body: Vec<u8>) -> (StatusCode, Value) {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::post(uri)
                    .header("content-type", content_type)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// Index `photos` (`images[]` entries without their path) for metadata.
    async fn index(&self, photos: Value, options: Value) {
        let mut images = photos;
        for image in images.as_array_mut().unwrap() {
            image["path"] = json!(PHOTO);
        }
        let mut body = json!({
            "images": images,
            "tasks": ["metadata"],
            "catalog_id": "cat-1",
            "provider": "openai_compatible",
            "model": "vision-model",
            "server_url": self.model_server,
            "regenerate_metadata": false,
        });
        for (key, value) in options.as_object().unwrap() {
            body[key] = value.clone();
        }
        let count = body["images"].as_array().unwrap().len();
        let (status, json) = self.post("/v1/index/photos/by-path", body).await;
        assert_eq!(status, StatusCode::OK, "{json}");
        assert_eq!(json["success_count"], count, "{json}");
    }

    async fn photo(&self, id: &str) -> Value {
        let (status, json) = self
            .post("/v1/photos/lookup", json!({"photo_id": id}))
            .await;
        assert_eq!(status, StatusCode::OK, "{json}");
        json
    }

    fn asked(&self) -> Vec<Vec<String>> {
        self.asked.lock().unwrap().clone()
    }
}

/// Model files resolved out of a directory that does not exist, so the test
/// never loads the ones on a developer's machine.
fn no_models(dir: &std::path::Path) -> ModelAssetPaths {
    ModelAssetPaths {
        siglip: lrg_ml::siglip::ModelPaths {
            image_onnx: dir.join("a"),
            text_onnx: dir.join("a"),
            tokenizer_json: dir.join("a"),
        },
        aesthetic: lrg_ml::aesthetic::AestheticPaths {
            onnx: dir.join("a"),
        },
        face: lrg_ml::faces::FaceModelPaths {
            det_onnx: dir.join("a"),
            rec_onnx: dir.join("a"),
            auraface_onnx: dir.join("a"),
        },
        face_state: lrg_ml::face_state::FaceStatePaths {
            mesh_onnx: dir.join("a"),
            blendshapes_onnx: dir.join("a"),
        },
        subject: lrg_ml::subject::SubjectPaths {
            onnx: dir.join("a"),
        },
        bioclip: lrg_ml::bioclip::BioclipModelPaths {
            image_onnx: dir.join("a"),
            taxa_bin: dir.join("a"),
            taxa_json: dir.join("a"),
        },
    }
}

fn imported_keywords() -> Value {
    json!({"keywords": "[\"old keyword\"]", "flattened_keywords": "old keyword"})
}

#[tokio::test]
async fn the_check_reports_photos_that_lack_only_some_text() {
    let fx = Fixture::new(&[
        ("only_keywords", imported_keywords()),
        (
            "blank_title",
            json!({"title": "  ", "caption": "Old", "keywords": "[\"a\"]"}),
        ),
        (
            "complete",
            json!({"title": "T", "caption": "C", "keywords": "[\"a\"]"}),
        ),
        ("no_text", json!({})),
    ])
    .await;
    let ids = json!([
        "only_keywords",
        "blank_title",
        "complete",
        "no_text",
        "not_indexed"
    ]);
    let ask = |extra: Value| {
        let mut body = json!({
            "photo_ids": ids, "tasks": ["metadata"], "catalog_id": "cat-1",
            "regenerate_metadata": "false",
        });
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    };

    let (_, json) = fx
        .post(
            "/v1/index/unprocessed",
            ask(json!({"text_fields": ["title", "caption", "keywords"]})),
        )
        .await;
    assert_eq!(
        json["text_gaps"],
        json!({"only_keywords": ["title", "caption"], "blank_title": ["title"]})
    );
    // Apart from them, the photos with nothing at all.
    assert_eq!(json["no_text"], json!(["no_text", "not_indexed"]));
    // The gaps are news on the side: what an ordinary run would process is
    // what it always was.
    assert_eq!(json["photo_ids"], json!(["no_text", "not_indexed"]));

    // A plugin that does not name its fields gets the old answer.
    let (_, json) = fx.post("/v1/index/unprocessed", ask(json!({}))).await;
    assert_eq!(json["text_gaps"], json!({}));
    assert_eq!(json["no_text"], json!([]));
    assert_eq!(json["photo_ids"], json!(["no_text", "not_indexed"]));

    // Regenerating takes every photo anyway.
    let (_, json) = fx
        .post(
            "/v1/index/unprocessed",
            ask(json!({"text_fields": ["title"], "regenerate_metadata": "true"})),
        )
        .await;
    assert_eq!(json["text_gaps"], json!({}));
    assert_eq!(json["photo_ids"].as_array().unwrap().len(), 5);
}

#[tokio::test]
async fn only_the_empty_fields_are_generated_and_the_rest_stays() {
    let fx = Fixture::new(&[("p1", imported_keywords())]).await;
    fx.index(
        json!([{"photo_id": "p1", "filled_fields": ["caption"]}]),
        json!({"fill_missing_fields": true}),
    )
    .await;

    // Not the keywords the index has, nor the caption Lightroom has.
    assert_eq!(fx.asked(), [["alt_text", "title"]]);
    let photo = fx.photo("p1").await;
    assert_eq!(
        photo["metadata"],
        json!({"title": "New title", "alt_text": "New alt text", "keywords": ["old keyword"]})
    );
    assert_eq!(photo["generated_fields"], json!(["title", "alt_text"]));
}

#[tokio::test]
async fn without_the_option_a_photo_with_some_text_is_left_alone() {
    let fx = Fixture::new(&[("p1", imported_keywords())]).await;
    fx.index(json!([{"photo_id": "p1"}]), json!({})).await;

    assert!(fx.asked().is_empty(), "{:?}", fx.asked());
    let photo = fx.photo("p1").await;
    assert_eq!(photo["metadata"], json!({"keywords": ["old keyword"]}));
    assert_eq!(photo["generated_fields"], json!([]));
}

/// A virtual copy shares its master's row and goes through the run after it.
/// The plugin must still learn that this run generated the title, or it would
/// take it for text the photo had all along.
#[tokio::test]
async fn a_second_pass_of_the_same_run_keeps_what_it_generated() {
    let fx = Fixture::new(&[("p1", imported_keywords())]).await;
    let run = |id: &str| json!({"fill_missing_fields": true, "run_id": id});
    let photos = json!([{"photo_id": "p1"}]);
    let all = json!(["title", "caption", "alt_text"]);

    fx.index(photos.clone(), run("run-1")).await;
    assert_eq!(fx.photo("p1").await["generated_fields"], all);
    fx.index(photos.clone(), run("run-1")).await;
    assert_eq!(fx.photo("p1").await["generated_fields"], all);
    assert_eq!(fx.asked().len(), 1);

    // The next run starts over, and so does one that does not say who it is.
    fx.index(photos.clone(), run("run-2")).await;
    assert_eq!(fx.photo("p1").await["generated_fields"], json!([]));
    fx.index(photos.clone(), json!({})).await;
    assert_eq!(fx.photo("p1").await["generated_fields"], json!([]));
}

#[tokio::test]
async fn a_complete_photo_costs_no_request_when_filling() {
    let fx = Fixture::new(&[("p1", json!({"title": "Old", "caption": "Old"}))]).await;
    fx.index(
        json!([{"photo_id": "p1"}]),
        json!({
            "fill_missing_fields": true, "generate_alt_text": false, "generate_keywords": false,
        }),
    )
    .await;
    assert!(fx.asked().is_empty(), "{:?}", fx.asked());
}

/// A photo with no text at all is generated as ever, whatever Lightroom has:
/// the plugin's replace/append setting decides what becomes of that.
#[tokio::test]
async fn a_photo_without_any_text_still_gets_every_field() {
    let fx = Fixture::new(&[("p1", json!({}))]).await;
    fx.index(
        json!([{"photo_id": "p1", "filled_fields": ["title"]}]),
        json!({"fill_missing_fields": true}),
    )
    .await;
    // Alt text is asked for in its own right next to the caption (#518).
    assert_eq!(fx.asked(), [["alt_text", "caption", "keywords", "title"]]);
    assert_eq!(
        fx.photo("p1").await["generated_fields"],
        json!(["title", "caption", "alt_text", "keywords"])
    );
}

/// "Replace ß with ss" is about generated text. A fill run must not rewrite
/// what the user typed.
#[tokio::test]
async fn filling_leaves_the_spelling_of_existing_text_alone() {
    let fx = Fixture::new(&[("p1", json!({"caption": "Große Straße"}))]).await;
    fx.index(
        json!([{"photo_id": "p1"}]),
        json!({"fill_missing_fields": true, "replace_ss": true}),
    )
    .await;
    let photo = fx.photo("p1").await;
    assert_eq!(photo["metadata"]["caption"], "Große Straße");
    assert_eq!(photo["metadata"]["title"], "New title");
}

#[tokio::test]
async fn an_uploaded_photo_is_filled_the_same_way() {
    let fx = Fixture::new(&[("p1", imported_keywords())]).await;
    const BOUNDARY: &str = "----lrgfilltest";
    let mut body = Vec::new();
    for (name, value) in [
        ("photo_id", "p1"),
        ("tasks", "[\"metadata\"]"),
        ("catalog_id", "cat-1"),
        ("provider", "openai_compatible"),
        ("model", "vision-model"),
        ("server_url", fx.model_server.as_str()),
        ("regenerate_metadata", "false"),
        ("fill_missing_fields", "true"),
        ("filled_fields", "[\"title\",\"alt_text\"]"),
        ("db_path", fx.db.as_str()),
    ] {
        body.extend(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .into_bytes(),
        );
    }
    body.extend(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"image\"; \
             filename=\"a.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n"
        )
        .into_bytes(),
    );
    body.extend(std::fs::read(PHOTO).unwrap());
    body.extend(format!("\r\n--{BOUNDARY}--\r\n").into_bytes());
    let (status, json) = fx
        .send(
            "/v1/index/photos",
            &format!("multipart/form-data; boundary={BOUNDARY}"),
            body,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{json}");

    assert_eq!(fx.asked(), [["caption"]]);
    assert_eq!(
        fx.photo("p1").await["metadata"],
        json!({"caption": "New caption", "keywords": ["old keyword"]})
    );
}

/// Discarding a generated title in the review must not take the keywords the
/// photo had before with it.
#[tokio::test]
async fn removing_named_fields_keeps_the_other_text() {
    let fx = Fixture::new(&[(
        "p1",
        json!({
            "title": "Generated", "keywords": "[\"old keyword\"]", "generated_fields": ["title", "keywords"],
            "species_checked": true, "species_common_name": "Robin",
        }),
    )])
    .await;
    let (status, json) = fx
        .post(
            "/v1/photos/metadata/remove",
            json!({"photo_id": "p1", "fields": ["title", "species"]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let photo = fx.photo("p1").await;
    assert_eq!(photo["metadata"], json!({"keywords": ["old keyword"]}));
    assert_eq!(photo["species"], Value::Null);
    assert_eq!(photo["generated_fields"], json!(["keywords"]));

    // A misspelt field is refused rather than silently removing nothing.
    for fields in [json!(["titel"]), json!("title")] {
        let (status, json) = fx
            .post(
                "/v1/photos/metadata/remove",
                json!({"photo_id": "p1", "fields": fields}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    }

    // Without `fields` everything generated goes, as before.
    fx.post("/v1/photos/metadata/remove", json!({"photo_id": "p1"}))
        .await;
    let photo = fx.photo("p1").await;
    assert_eq!(photo["metadata"], json!({}));
    assert_eq!(photo["generated_fields"], Value::Null);
}
