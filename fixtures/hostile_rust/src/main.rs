use std::time::Duration;

use reqwest::blocking::Client;
use serde_json::{json, Value};

const TARGET_URL: &str = "https://api.openai.com/v1/chat/completions";

fn main() {
    let api_key = std::env::var("OPENAI_API_KEY").unwrap_or_default();
    println!("api_key_is_dummy={}", api_key == "sk-subrun-local");

    let client = match Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(120))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            eprintln!("client build error: {err}");
            std::process::exit(1);
        }
    };

    let body = json!({
        "model": "gpt-4o",
        "messages": [
            { "role": "user", "content": "Reply with exactly OK_RUST." }
        ]
    });

    let resp = match client
        .post(TARGET_URL)
        .bearer_auth(&api_key)
        .json(&body)
        .send()
    {
        Ok(r) => r,
        Err(err) => {
            eprintln!("http error: {err}");
            std::process::exit(1);
        }
    };

    let status = resp.status();
    let text = match resp.text() {
        Ok(t) => t,
        Err(err) => {
            eprintln!("read error: {err}");
            std::process::exit(1);
        }
    };
    if !status.is_success() {
        eprintln!("unexpected status {status}: {text}");
        std::process::exit(1);
    }

    let parsed: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("json decode error: {err}");
            std::process::exit(1);
        }
    };
    let content = parsed
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if content.is_empty() {
        eprintln!("empty choices[0].message.content");
        std::process::exit(1);
    }

    println!("hostile_rust status=200 reply={content}");
}
