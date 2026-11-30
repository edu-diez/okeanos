//! List the models a provider offers, for the setup's model picker.
//!
//! Each provider family has its own listing endpoint and response shape. Parsing is
//! kept separate from the HTTP call so it can be tested against fixtures.

use crate::model::registry::ProviderKind;
use serde_json::Value;
use std::time::Duration;

/// Give up on a listing after this long; the user can still type a model name.
const LIST_TIMEOUT: Duration = Duration::from_secs(15);

/// Ask the provider at `base_url` for its model ids, sorted and de-duplicated.
///
/// `api_key` may be empty for providers that need none (e.g. local Ollama). The error is a
/// short, user-facing sentence.
pub async fn list_models(
    kind: ProviderKind,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<String>, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("no base URL".to_string());
    }
    let client = crate::model::http::provider_client();
    let mut request = match kind {
        ProviderKind::Anthropic => client
            .get(format!("{base}/v1/models"))
            .query(&[("limit", "1000")])
            .header("anthropic-version", "2023-06-01")
            .header("x-api-key", api_key),
        ProviderKind::Google => client
            .get(format!("{base}/v1beta/models"))
            .query(&[("pageSize", "1000"), ("key", api_key)]),
        // OpenAI's own base URL omits `/v1`, the compatible ones include it.
        ProviderKind::OpenAI => client.get(format!("{base}/v1/models")),
        ProviderKind::OpenAICompatible => client.get(format!("{base}/models")),
    };
    if !api_key.is_empty() && matches!(kind, ProviderKind::OpenAI | ProviderKind::OpenAICompatible)
    {
        request = request.bearer_auth(api_key);
    }

    let response = request
        .timeout(LIST_TIMEOUT)
        .send()
        .await
        .map_err(describe_transport_error)?;
    let status = response.status();
    if !status.is_success() {
        return Err(match status.as_u16() {
            401 | 403 => "the provider rejected the API key".to_string(),
            404 => "this endpoint has no model list".to_string(),
            code => format!("the provider answered HTTP {code}"),
        });
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "the model list was not valid JSON".to_string())?;
    let ids = parse_model_ids(kind, &body);
    if ids.is_empty() {
        return Err("the provider returned no models".to_string());
    }
    Ok(ids)
}

fn describe_transport_error(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "the request timed out".to_string()
    } else if e.is_connect() {
        "could not connect (is the base URL right and the server running?)".to_string()
    } else {
        "the request failed".to_string()
    }
}

/// Extract model ids from a listing response, sorted case-insensitively without duplicates.
pub fn parse_model_ids(kind: ProviderKind, body: &Value) -> Vec<String> {
    let mut ids: Vec<String> = match kind {
        // Gemini lists embedding/tuning models too; only generative ones are usable.
        ProviderKind::Google => body
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|m| {
                m.get("supportedGenerationMethods")
                    .and_then(Value::as_array)
                    .is_none_or(|methods| {
                        methods
                            .iter()
                            .any(|x| x.as_str() == Some("generateContent"))
                    })
            })
            .filter_map(|m| m.get("name").and_then(Value::as_str))
            .map(|n| n.strip_prefix("models/").unwrap_or(n).to_string())
            .collect(),
        _ => body
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| m.get("id").and_then(Value::as_str))
            .map(str::to_string)
            .collect(),
    };
    ids.retain(|id| !id.is_empty());
    ids.sort_by_key(|id| id.to_lowercase());
    ids.dedup();
    ids
}

/// Indices of `ids` matching every whitespace-separated term of `query`
/// (case-insensitive substring), in list order. An empty query matches everything.
pub fn filter_models(ids: &[String], query: &str) -> Vec<usize> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    ids.iter()
        .enumerate()
        .filter(|(_, id)| {
            let id = id.to_lowercase();
            terms.iter().all(|t| id.contains(t.as_str()))
        })
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn openai_style_listing_is_sorted_and_deduplicated() {
        let body = json!({"object": "list", "data": [
            {"id": "gpt-4o"}, {"id": "GPT-3.5"}, {"id": "gpt-4o"}, {"id": ""}, {"nope": 1}
        ]});
        assert_eq!(
            parse_model_ids(ProviderKind::OpenAICompatible, &body),
            ["GPT-3.5", "gpt-4o"]
        );
    }

    #[test]
    fn anthropic_listing_reads_data_ids() {
        let body = json!({"data": [{"id": "claude-sonnet-4", "type": "model"}], "has_more": false});
        assert_eq!(
            parse_model_ids(ProviderKind::Anthropic, &body),
            ["claude-sonnet-4"]
        );
    }

    #[test]
    fn google_listing_keeps_generative_models_and_strips_prefix() {
        let body = json!({"models": [
            {"name": "models/gemini-1.5-pro", "supportedGenerationMethods": ["generateContent", "countTokens"]},
            {"name": "models/text-embedding-004", "supportedGenerationMethods": ["embedContent"]},
            {"name": "models/gemini-flash"}
        ]});
        assert_eq!(
            parse_model_ids(ProviderKind::Google, &body),
            ["gemini-1.5-pro", "gemini-flash"]
        );
    }

    #[test]
    fn unexpected_shapes_give_no_models() {
        assert!(parse_model_ids(ProviderKind::OpenAI, &json!({"error": "x"})).is_empty());
        assert!(parse_model_ids(ProviderKind::Google, &json!([])).is_empty());
    }

    #[test]
    fn filter_requires_every_term_case_insensitively() {
        let ids: Vec<String> = ["openai/gpt-4o", "openai/gpt-4o-mini", "anthropic/claude-3"]
            .map(String::from)
            .to_vec();
        assert_eq!(filter_models(&ids, ""), [0, 1, 2]);
        assert_eq!(filter_models(&ids, "GPT mini"), [1]);
        assert_eq!(filter_models(&ids, "claude  3"), [2]);
        assert!(filter_models(&ids, "llama").is_empty());
    }

    /// Serve one canned response on localhost and return (base URL, the request received).
    async fn serve_once(status: &str, body: &str) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = socket.read(&mut buf).await.unwrap();
            socket.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).to_string()
        });
        (base, handle)
    }

    #[tokio::test]
    async fn lists_models_with_bearer_auth_from_the_models_endpoint() {
        let (base, server) = serve_once("200 OK", r#"{"data":[{"id":"b"},{"id":"a"}]}"#).await;
        let ids = list_models(
            ProviderKind::OpenAICompatible,
            &format!("{base}/v1/"),
            "sk-test",
        )
        .await
        .unwrap();
        assert_eq!(ids, ["a", "b"]);
        let request = server.await.unwrap().to_lowercase();
        assert!(request.starts_with("get /v1/models "), "{request}");
        assert!(
            request.contains("authorization: bearer sk-test"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn keyless_local_server_gets_no_auth_header() {
        let (base, server) = serve_once("200 OK", r#"{"data":[{"id":"llama3"}]}"#).await;
        list_models(ProviderKind::OpenAICompatible, &base, "")
            .await
            .unwrap();
        assert!(
            !server
                .await
                .unwrap()
                .to_lowercase()
                .contains("authorization")
        );
    }

    #[tokio::test]
    async fn anthropic_uses_its_own_headers_and_path() {
        let (base, server) = serve_once("200 OK", r#"{"data":[{"id":"claude-x"}]}"#).await;
        list_models(ProviderKind::Anthropic, &base, "k")
            .await
            .unwrap();
        let request = server.await.unwrap().to_lowercase();
        assert!(
            request.starts_with("get /v1/models?limit=1000 "),
            "{request}"
        );
        assert!(request.contains("x-api-key: k"), "{request}");
        assert!(
            request.contains("anthropic-version: 2023-06-01"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn http_failures_become_readable_errors() {
        let (base, _s) = serve_once("401 Unauthorized", "{}").await;
        let err = list_models(ProviderKind::OpenAI, &base, "bad")
            .await
            .unwrap_err();
        assert!(err.contains("rejected the API key"), "{err}");

        let (base, _s) = serve_once("200 OK", r#"{"data":[]}"#).await;
        let err = list_models(ProviderKind::OpenAI, &base, "k")
            .await
            .unwrap_err();
        assert!(err.contains("no models"), "{err}");

        // Nothing is listening on a freshly released port.
        let port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let err = list_models(
            ProviderKind::OpenAICompatible,
            &format!("http://127.0.0.1:{port}"),
            "",
        )
        .await
        .unwrap_err();
        assert!(err.contains("could not connect"), "{err}");
    }
}
