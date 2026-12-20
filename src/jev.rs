use serde_json::{json, Value};
use std::time::Duration;

/// TypeSafe Jev: typed-решения (choice / score / noul) по состоянию
pub struct Jev {
    http: reqwest::Client,
    key: String,
    url: String,
    model: String,
}

impl Jev {
    pub fn from_env(model: String) -> Option<Self> {
        let key = std::env::var("TYPESAFE_API_KEY").ok().filter(|k| !k.is_empty())?;
        let url = std::env::var("TYPESAFE_API_URL")
            .unwrap_or_else(|_| "https://api.typesafe.ai/v1/systemone".into());
        let http = reqwest::Client::builder().timeout(Duration::from_secs(8)).build().ok()?;
        Some(Self { http, key, url, model })
    }

    pub async fn decide(&self, state: &Value, questions: &Value) -> anyhow::Result<Value> {
        let resp = self
            .http
            .post(&self.url)
            .bearer_auth(&self.key)
            .json(&json!({ "model": self.model, "state": state, "questions": questions }))
            .send()
            .await?;
        let status = resp.status();
        let body: Value = resp.json().await?;
        if !status.is_success() {
            anyhow::bail!("jev {status}: {body}");
        }
        Ok(body["answers"].clone())
    }
}

pub fn choice<'a>(answers: &'a Value, key: &str) -> Option<&'a str> {
    answers[key]["choice"].as_str()
}
