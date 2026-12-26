#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `/conferences/similar` ranking real rows: `demo/config`'s gather, the kernel's
//! `trovato_semantic` plugin and pgvector, with a stand-in for the embedding
//! provider on loopback.
//!
//! In a file of its own because the app loads the plugins that are enabled when
//! it is built, and the other suites need `trovato_semantic` off.
//!
//! Needs Postgres with pgvector, Redis and the assembled overlay with the kernel
//! plugin in it:
//!
//! ```text
//! cargo build --target wasm32-wasip1 --release && scripts/assemble-overlay.sh
//! scripts/build-kernel-plugins.sh
//! ```

#[path = "../../../tests/host/mod.rs"]
mod host;

#[path = "../../../tests/host/ai.rs"]
mod ai;

use host::serial;

const SEMANTIC: &str = "trovato_semantic";

/// The words the stand-in provider knows, one vector dimension each.
const WORDS: [&str; 3] = ["wombat", "quokka", "numbat"];

/// An OpenAI compatible `/embeddings` on loopback: a text's vector counts each
/// of [`WORDS`] in it, so texts sharing a word are near each other. Returns the
/// base URL, allowed through the kernel's own test hook.
async fn embedding_provider() -> String {
    let answer = |axum::Json(request): axum::Json<serde_json::Value>| async move {
        let text = request["input"].to_string().to_lowercase();
        let mut vector = vec![0.001_f64; 1536];
        for (dimension, word) in WORDS.iter().enumerate() {
            vector[dimension] += f64::from(u32::try_from(text.matches(word).count()).unwrap());
        }
        axum::Json(serde_json::json!({
            "object": "list",
            "model": request["model"],
            "data": [{"object": "embedding", "index": 0, "embedding": vector}],
            "usage": {"prompt_tokens": 1, "total_tokens": 1}
        }))
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let routes = axum::Router::new().route("/embeddings", axum::routing::post(answer));
        axum::serve(listener, routes).await.unwrap();
    });
    trovato_kernel::services::ai_provider::allow_loopback_provider_for_tests(&url);
    url
}

/// A visitor's search lists Live conferences closest first, and an Incoming one,
/// embedded or not, never.
#[test]
fn similar_conferences_lists_the_closest_live_conference_first() {
    serial(async {
        let pool = host::fresh_pool().await;
        host::prepare_app_database(&pool, &["ritrovo_access", SEMANTIC]).await;
        host::import_demo_config(&pool).await;
        let app = host::app().await;
        ai::point_providers_at(&pool, &embedding_provider().await).await;
        ai::set_fake_keys();

        let mut made = Vec::new();
        for (title, stage) in [
            ("Wombat Wombat Quokka Days", None),
            ("Quokka Quokka Wombat Days", None),
            ("Quokka Quokka Quokka Incoming", Some(host::INCOMING_STAGE)),
        ] {
            let item = host::create_conference(
                &pool,
                app.state.items(),
                title,
                stage,
                serde_json::json!({}),
            )
            .await;
            made.push(item.id);
        }
        app.state.cron().drain_plugin_queues().await.unwrap();
        let embedded: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM item_embeddings WHERE item_id = ANY($1)")
                .bind(&made)
                .fetch_one(&pool)
                .await
                .unwrap();
        host::settle_cache_generations().await;

        let mut pages = Vec::new();
        for word in ["wombat", "quokka"] {
            pages.push(
                app.get(&format!("/gather/ritrovo.similar_conferences?q={word}"), "")
                    .await,
            );
        }

        ai::unset_keys();
        for sql in [
            "DELETE FROM item_embeddings WHERE item_id = ANY($1)",
            "DELETE FROM item_embed_state WHERE item_key = ANY($1::text[])",
            "DELETE FROM item WHERE id = ANY($1)",
        ] {
            sqlx::query(sql).bind(&made).execute(&pool).await.unwrap();
        }
        trovato_kernel::plugin::status::set_status(
            &pool,
            SEMANTIC,
            trovato_kernel::plugin::status::STATUS_DISABLED,
        )
        .await
        .unwrap();

        assert!(embedded >= 2, "only {embedded} conferences were embedded");
        for (page, first, second) in [
            (
                &pages[0],
                "Wombat Wombat Quokka Days",
                "Quokka Quokka Wombat Days",
            ),
            (
                &pages[1],
                "Quokka Quokka Wombat Days",
                "Wombat Wombat Quokka Days",
            ),
        ] {
            assert_eq!(page.status, 200, "{}", page.body);
            let at = |title: &str| {
                page.body
                    .find(title)
                    .unwrap_or_else(|| panic!("{title} is not listed: {}", page.body))
            };
            assert!(
                at(first) < at(second),
                "{first} is not first: {}",
                page.body
            );
            assert!(
                !page.body.contains("Quokka Incoming"),
                "a visitor was shown an Incoming conference: {}",
                page.body
            );
        }
    });
}
