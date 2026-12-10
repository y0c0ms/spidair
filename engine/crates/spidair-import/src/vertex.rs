//! The Vertex AI provider entry for a GCP project: the `models.json` definition of `google-vertex:<project>`.
//! No key: the token comes from application default credentials when the provider is used.

use serde_json::{Value, json};

/// Pi's `google-vertex` model list (id, name, context window, output limit, reasoning, input, cost).
const MODELS: &str = include_str!("../data/vertex-models.json");

/// The provider id of a project: `google-vertex:<project>`.
pub fn vertex_id(project: &str) -> String {
    format!("google-vertex:{project}")
}

/// The Vertex AI host of a location: `{location}-aiplatform.googleapis.com`, or `aiplatform.googleapis.com` for
/// "global".
pub fn vertex_host(location: &str) -> String {
    if location == "global" {
        "aiplatform.googleapis.com".into()
    } else {
        format!("{location}-aiplatform.googleapis.com")
    }
}

/// The `models.json` provider definition for `project` in `location`.
pub fn vertex_entry(project: &str, location: &str) -> Value {
    let models: Value = serde_json::from_str(MODELS).unwrap_or_else(|_| json!([]));
    json!({
        "api": "google-vertex",
        "baseUrl": format!(
            "https://{}/v1/projects/{project}/locations/{location}/publishers/google",
            vertex_host(location)
        ),
        "models": models,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_has_host_path_models_and_no_key() {
        let e = vertex_entry("my-proj", "europe-west4");
        assert_eq!(
            e["baseUrl"],
            "https://europe-west4-aiplatform.googleapis.com/v1/projects/my-proj/locations/europe-west4/publishers/google"
        );
        assert_eq!(e["api"], "google-vertex");
        assert!(e.get("apiKey").is_none());
        assert!(e["models"].as_array().is_some_and(|m| !m.is_empty()));
        assert!(
            vertex_entry("p", "global")["baseUrl"]
                .as_str()
                .is_some_and(|u| u.starts_with("https://aiplatform.googleapis.com/v1/projects/p/locations/global/"))
        );
        assert_eq!(vertex_id("p"), "google-vertex:p");
    }
}
