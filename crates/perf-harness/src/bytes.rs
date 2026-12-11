//! Per-route response size baseline.
//!
//! Purpose: the number a payload change is judged on. `load` and `journey`
//! report bytes for the requests they drive, but the payload work moves
//! specific reads (the ticket list, a detail, search, the directories), so the
//! baseline has to name each route and its size on one fixture.
//!
//! The run logs in through the real flow and reads each body to the end. By
//! default the client negotiates identity, so the figure is the representation
//! the server produced. Pass `--accept-encoding` to send a real
//! `Accept-Encoding` header: the client does not decode, so the same table then
//! records encoded wire bytes and the `content-encoding` the server chose. Two
//! runs against one fixture are what separate "the payload shrank" from "the
//! encoding helped".
//!
//! Non-purpose: no latency claim. `load` and `journey` own timing, and mixing
//! the two would make a size change look like a speed change.

use anyhow::Context;
use serde::Serialize;
use std::time::Duration;

/// Configuration for one baseline run.
#[derive(Debug, Clone)]
pub struct BytesConfig {
    pub base_url: String,
    /// `Accept-Encoding` to send on every request. `None` measures the
    /// representation; a value measures encoded wire bytes, because the client
    /// is built without decompression support and returns what arrived.
    pub accept_encoding: Option<String>,
}

/// One route's response.
#[derive(Debug, Clone, Serialize)]
pub struct RouteBytes {
    /// Human label for the table row.
    pub label: &'static str,
    pub method: &'static str,
    pub path: String,
    pub status: u16,
    pub bytes: u64,
    /// The `content-encoding` the server chose, when it chose one.
    pub encoding: Option<String>,
}

/// The whole run.
#[derive(Debug, Clone, Serialize)]
pub struct BytesReport {
    pub base_url: String,
    pub routes: Vec<RouteBytes>,
}

fn encoding_of(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get("content-encoding")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Fetches one authenticated route and returns `(status, bytes, encoding)`.
async fn one(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    path: &str,
) -> anyhow::Result<(u16, u64, Option<String>)> {
    let response = client
        .get(format!("{base}{path}"))
        .bearer_auth(token)
        .send()
        .await
        .with_context(|| format!("GET {path} failed"))?;
    let status = response.status().as_u16();
    let encoding = encoding_of(&response);
    let body = response.bytes().await?;
    Ok((status, body.len() as u64, encoding))
}

/// Runs the baseline: log in, resolve one ticket id, then measure each route.
pub async fn run(config: &BytesConfig) -> anyhow::Result<BytesReport> {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(30));
    if let Some(encoding) = &config.accept_encoding {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::ACCEPT_ENCODING,
            encoding
                .parse()
                .with_context(|| format!("invalid --accept-encoding value {encoding:?}"))?,
        );
        builder = builder.default_headers(headers);
    }
    let client = builder.build().context("build http client")?;
    let token = crate::session::login(&client, &config.base_url).await?;
    let base = config.base_url.trim_end_matches('/');

    // The list is measured first, and its first row names the detail route.
    // One request does both, so the two rows describe the same page.
    let list_path = "/api/v1/tickets?limit=50";
    let list = client
        .get(format!("{base}{list_path}"))
        .bearer_auth(&token)
        .send()
        .await
        .context("ticket list request failed")?;
    let list_status = list.status().as_u16();
    let list_encoding = encoding_of(&list);
    let list_body = list.bytes().await?;
    let first_id = serde_json::from_slice::<serde_json::Value>(&list_body)
        .ok()
        .and_then(|value| value.as_array().and_then(|rows| rows.first()).cloned())
        .and_then(|row| row.get("id").and_then(|id| id.as_str()).map(str::to_owned));

    let mut routes = vec![RouteBytes {
        label: "ticket list (50 rows)",
        method: "GET",
        path: list_path.to_string(),
        status: list_status,
        bytes: list_body.len() as u64,
        encoding: list_encoding,
    }];

    if let Some(id) = first_id {
        let path = format!("/api/v1/tickets/{id}");
        let (status, bytes, encoding) = one(&client, base, &token, &path).await?;
        routes.push(RouteBytes {
            label: "ticket detail",
            method: "GET",
            path,
            status,
            bytes,
            encoding,
        });
    }

    for (label, path) in [
        ("search (20 rows)", "/api/v1/search?q=network&limit=20"),
        ("board navigation", "/api/v1/boards/nav"),
        ("client directory", "/api/v1/clients"),
    ] {
        let (status, bytes, encoding) = one(&client, base, &token, path).await?;
        routes.push(RouteBytes {
            label,
            method: "GET",
            path: path.to_string(),
            status,
            bytes,
            encoding,
        });
    }

    // The OpenAPI document is public, so it is measured without the token and
    // still belongs in the table: it is the largest JSON the API serves.
    let path = "/openapi.json";
    let response = client
        .get(format!("{base}{path}"))
        .send()
        .await
        .context("GET /openapi.json failed")?;
    let status = response.status().as_u16();
    let encoding = encoding_of(&response);
    let body = response.bytes().await?;
    routes.push(RouteBytes {
        label: "OpenAPI document",
        method: "GET",
        path: path.to_string(),
        status,
        bytes: body.len() as u64,
        encoding,
    });

    let failed: Vec<&RouteBytes> = routes.iter().filter(|route| route.status >= 400).collect();
    anyhow::ensure!(
        failed.is_empty(),
        "byte baseline refused: {} route(s) answered 400 or above, so their sizes are error bodies: {}",
        failed.len(),
        failed
            .iter()
            .map(|route| format!("{} -> {}", route.path, route.status))
            .collect::<Vec<_>>()
            .join(", ")
    );

    Ok(BytesReport {
        base_url: config.base_url.clone(),
        routes,
    })
}

/// Renders the report as the Markdown table the pull request carries.
#[must_use]
pub fn markdown(report: &BytesReport) -> String {
    let mut out = String::from("| Route | Status | Bytes | Encoding |\n|---|---|---|---|\n");
    for route in &report.routes {
        out.push_str(&format!(
            "| `{}` | {} | {} | {} |\n",
            route.path,
            route.status,
            route.bytes,
            route.encoding.as_deref().unwrap_or("identity"),
        ));
    }
    out
}
