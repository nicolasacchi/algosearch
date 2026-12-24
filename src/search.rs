use crate::error::{AppError, AppResult};
use crate::registry::AlgoliaIndex;
use crate::schema::{self, FieldMapping};
use serde::{Deserialize, Serialize};

/// Base URL of the Algolia API for an application. `ALGOSEARCH_BASE_URL`
/// replaces it, so that tests can use a local server.
pub fn base_url(app_id: &str) -> String {
    match std::env::var("ALGOSEARCH_BASE_URL") {
        Ok(url) if !url.is_empty() => url.trim_end_matches('/').to_string(),
        _ => format!("https://{app_id}-dsn.algolia.net"),
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchResponse {
    pub site: String,
    pub query: String,
    pub total_hits: u64,
    pub results: Vec<SearchHit>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SearchHit {
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hierarchy: Vec<String>,
    pub snippet: Option<String>,
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brand: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// All raw fields from the Algolia hit (included in JSON output only)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
}

pub async fn search_algolia(
    client: &reqwest::Client,
    app_id: &str,
    api_key: &str,
    index_name: &str,
    query: &str,
    filters: &[(String, String)],
    hits_per_page: u32,
) -> AppResult<AlgoliaRawResponse> {
    let url = format!("{}/1/indexes/{}/query", base_url(app_id), index_name);

    let facet_filters: Vec<String> = filters
        .iter()
        .map(|(k, v)| format!("{}:{}", k, v))
        .collect();

    let mut body = serde_json::json!({
        "query": query,
        "hitsPerPage": hits_per_page,
        "attributesToRetrieve": ["*"],
        "attributesToSnippet": ["*:40"],
    });

    if !facet_filters.is_empty() {
        body["facetFilters"] = serde_json::json!(facet_filters);
    }

    let resp = client
        .post(&url)
        .header("x-algolia-application-id", app_id)
        .header("x-algolia-api-key", api_key)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await?;

    let status = resp.status();
    if status == 403 {
        return Err(AppError::AlgoliaApi {
            status: 403,
            message: "forbidden — API key may have expired or rotated".to_string(),
            suggestion: Some("try: algosearch refresh <site>".to_string()),
        });
    }
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::AlgoliaApi {
            status: status.as_u16(),
            message: text,
            suggestion: None,
        });
    }

    let raw: AlgoliaRawResponse = resp.json().await?;
    Ok(raw)
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct AlgoliaRawResponse {
    pub hits: Vec<serde_json::Value>,
    #[serde(rename = "nbHits")]
    pub nb_hits: u64,
    #[serde(default)]
    pub facets: Option<serde_json::Value>,
    #[serde(rename = "nbPages", default)]
    pub nb_pages: Option<u64>,
    pub page: Option<u64>,
}

/// Response from the multi-query endpoint `/1/indexes/*/queries`.
#[derive(Debug, Deserialize)]
pub struct AlgoliaMultiQueryResponse {
    pub results: Vec<AlgoliaRawResponse>,
}

/// A single query within a multi-query batch.
#[derive(Debug, Serialize, Clone)]
pub struct MultiQueryRequest {
    #[serde(rename = "indexName")]
    pub index_name: String,
    pub params: String,
}

/// Search with pagination support.
#[allow(clippy::too_many_arguments)]
pub async fn search_algolia_paged(
    client: &reqwest::Client,
    app_id: &str,
    api_key: &str,
    index_name: &str,
    query: &str,
    filters: &[(String, String)],
    hits_per_page: u32,
    page: u32,
) -> AppResult<AlgoliaRawResponse> {
    let url = format!("{}/1/indexes/{}/query", base_url(app_id), index_name);

    let facet_filters: Vec<String> = filters
        .iter()
        .map(|(k, v)| format!("{}:{}", k, v))
        .collect();

    let mut body = serde_json::json!({
        "query": query,
        "hitsPerPage": hits_per_page,
        "page": page,
        "attributesToRetrieve": ["*"],
        "attributesToSnippet": ["*:40"],
    });

    if !facet_filters.is_empty() {
        body["facetFilters"] = serde_json::json!(facet_filters);
    }

    let resp = client
        .post(&url)
        .header("x-algolia-application-id", app_id)
        .header("x-algolia-api-key", api_key)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await?;

    let status = resp.status();
    if status == 403 {
        return Err(AppError::AlgoliaApi {
            status: 403,
            message: "forbidden — API key may have expired or rotated".to_string(),
            suggestion: Some("try: algosearch refresh <site>".to_string()),
        });
    }
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::AlgoliaApi {
            status: status.as_u16(),
            message: text,
            suggestion: None,
        });
    }

    let raw: AlgoliaRawResponse = resp.json().await?;
    Ok(raw)
}

/// POST a JSON body to the Algolia API and parse the answer.
async fn post<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    index: &AlgoliaIndex,
    path: &str,
    body: &serde_json::Value,
) -> AppResult<T> {
    let resp = client
        .post(format!("{}{}", base_url(&index.app_id), path))
        .header("x-algolia-application-id", &index.app_id)
        .header("x-algolia-api-key", &index.api_key)
        .json(body)
        .send()
        .await?;

    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::AlgoliaApi {
            status: status.as_u16(),
            message: text,
            suggestion: (status == 403).then(|| "try: algosearch refresh <site>".to_string()),
        });
    }
    Ok(resp.json().await?)
}

/// The most facet values Algolia returns for one attribute.
pub const MAX_FACET_VALUES: u32 = 1000;

/// The most records Algolia returns in one page, for search and browse.
pub const MAX_HITS_PER_PAGE: u32 = 1000;

/// Values of a facet with their record counts, most frequent first.
pub struct Facets {
    pub values: Vec<(String, u64)>,
    /// Records that match the filters, with or without the attribute.
    pub nb_hits: u64,
}

/// Fetch the facet values of an attribute, at most `MAX_FACET_VALUES`.
pub async fn fetch_facets(
    client: &reqwest::Client,
    index: &AlgoliaIndex,
    facet_attribute: &str,
    max_values: u32,
    facet_filters: &[String],
) -> AppResult<Facets> {
    let mut body = serde_json::json!({
        "query": "",
        "hitsPerPage": 0,
        "facets": [facet_attribute],
        "maxValuesPerFacet": max_values.min(MAX_FACET_VALUES),
        "analytics": false,
        "distinct": false,
        "enableRules": false,
    });
    if !facet_filters.is_empty() {
        body["facetFilters"] = serde_json::json!(facet_filters);
    }

    let path = format!("/1/indexes/{}/query", index.index_name);
    let raw: AlgoliaRawResponse = post(client, index, &path, &body).await?;

    let mut values: Vec<(String, u64)> = raw
        .facets
        .as_ref()
        .and_then(|f| f.get(facet_attribute))
        .and_then(|v| v.as_object())
        .map(|facets| {
            facets
                .iter()
                .map(|(name, count)| (name.clone(), count.as_u64().unwrap_or(0)))
                .collect()
        })
        .unwrap_or_default();
    values.sort_by_key(|b| std::cmp::Reverse(b.1));
    Ok(Facets {
        values,
        nb_hits: raw.nb_hits,
    })
}

/// Execute a batch of queries in a single API call using the multi-query endpoint.
pub async fn multi_query(
    client: &reqwest::Client,
    index: &AlgoliaIndex,
    queries: &[MultiQueryRequest],
) -> AppResult<AlgoliaMultiQueryResponse> {
    let body = serde_json::json!({ "requests": queries });
    post(client, index, "/1/indexes/*/queries", &body).await
}

/// One page of the browse endpoint. There is no cursor on the last page.
#[derive(Debug, Deserialize)]
pub struct BrowseResponse {
    pub hits: Vec<serde_json::Value>,
    pub cursor: Option<String>,
}

/// Read one page of the records of an index. Unlike a search, browsing has no
/// limit on the number of records, but the key needs the `browse` ACL.
pub async fn browse(
    client: &reqwest::Client,
    index: &AlgoliaIndex,
    facet_filters: &[String],
    attributes: Option<&[&str]>,
    cursor: Option<&str>,
) -> AppResult<BrowseResponse> {
    let mut body = serde_json::json!({
        "query": "",
        "hitsPerPage": MAX_HITS_PER_PAGE,
        "attributesToRetrieve": attributes.unwrap_or(&["*"]),
    });
    if !facet_filters.is_empty() {
        body["facetFilters"] = serde_json::json!(facet_filters);
    }
    if let Some(cursor) = cursor {
        body["cursor"] = serde_json::json!(cursor);
    }
    let path = format!("/1/indexes/{}/browse", index.index_name);
    post(client, index, &path, &body).await
}

/// Build the multi-query params string of an export page. Deduplication
/// (`distinct`) and rules are off, because both hide records.
pub fn build_export_params(
    facet_filters: &[String],
    page: u32,
    attributes: Option<&[&str]>,
) -> String {
    let mut params = vec![
        "query=".to_string(),
        format!("hitsPerPage={MAX_HITS_PER_PAGE}"),
        format!("page={page}"),
        "distinct=false".to_string(),
        "enableRules=false".to_string(),
        "analytics=false".to_string(),
        "attributesToHighlight=%5B%5D".to_string(), // []
        "attributesToSnippet=%5B%5D".to_string(),
    ];

    let attributes = serde_json::json!(attributes.unwrap_or(&["*"])).to_string();
    params.push(format!(
        "attributesToRetrieve={}",
        urlencoding::encode(&attributes)
    ));

    if !facet_filters.is_empty() {
        let filters = serde_json::json!(facet_filters).to_string();
        params.push(format!("facetFilters={}", urlencoding::encode(&filters)));
    }

    params.join("&")
}

/// Convert a raw Algolia hit into a SearchHit using the field mapping.
/// Falls back to DocSearch defaults when no mapping is provided.
pub fn convert_hit(
    hit: &serde_json::Value,
    mapping: Option<&FieldMapping>,
    include_raw: bool,
) -> SearchHit {
    let default = schema::default_docsearch_mapping();
    let m = mapping.unwrap_or(&default);

    // Extract hierarchy breadcrumbs (DocSearch-style)
    let hierarchy: Vec<String> = m
        .hierarchy
        .iter()
        .filter_map(|path| schema::extract_string(hit, path))
        .filter(|s| !s.is_empty())
        .collect();

    // Title: from mapping field, or deepest hierarchy level
    let title = if let Some(title_path) = &m.title {
        schema::extract_string(hit, title_path)
    } else {
        hierarchy.last().cloned()
    };

    // Snippet: try _snippetResult for the description field first, then raw field
    let snippet = extract_snippet(hit, m);

    // URL: base + optional anchor fragment
    let url = build_url(hit, m);

    // Optional fields — for price, prefer pre-formatted strings over raw numbers
    let price = m.price.as_ref().and_then(|p| {
        // Try formatted variant first (e.g. "priceFormatted" or "price.formatted")
        let formatted_key = format!("{}Formatted", p);
        let dotted_key = format!("{}.formatted", p);
        schema::extract_string(hit, &formatted_key)
            .or_else(|| schema::extract_string(hit, &dotted_key))
            .or_else(|| schema::extract_string(hit, p))
    });
    let image = m
        .image
        .as_ref()
        .and_then(|p| schema::extract_string(hit, p));
    let brand = m
        .brand
        .as_ref()
        .and_then(|p| schema::extract_string(hit, p));
    let category = m
        .category
        .as_ref()
        .and_then(|p| schema::extract_string(hit, p));
    let hit_type = schema::extract_string(hit, "type");

    // Strip raw of internal Algolia fields for cleaner output
    let raw = if include_raw {
        let mut cleaned = hit.clone();
        if let Some(obj) = cleaned.as_object_mut() {
            obj.retain(|k, _| !k.starts_with('_') && k != "objectID");
        }
        Some(cleaned)
    } else {
        None
    };

    SearchHit {
        title,
        hierarchy,
        snippet,
        url,
        hit_type,
        price,
        image,
        brand,
        category,
        raw,
    }
}

/// Cut a text to at most `max` bytes, never inside a character.
fn truncate(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    format!("{}...", &s[..s.floor_char_boundary(max)])
}

/// Try to extract a snippet from the Algolia _snippetResult, falling back to the raw field.
fn extract_snippet(hit: &serde_json::Value, m: &FieldMapping) -> Option<String> {
    if let Some(desc_field) = &m.description {
        // Try _snippetResult.<field>.value first (Algolia's snippet format)
        if let Some(snippet_val) = hit
            .get("_snippetResult")
            .and_then(|sr| sr.get(desc_field.as_str()))
            .and_then(|c| c.get("value"))
            .and_then(|v| v.as_str())
        {
            return Some(snippet_val.to_string());
        }
        // Fall back to raw field value
        if let Some(s) = schema::extract_string(hit, desc_field) {
            // Truncate long descriptions for display
            return Some(truncate(s, 200));
        }
    }
    None
}

/// Build a URL from the mapping, optionally appending an anchor fragment.
fn build_url(hit: &serde_json::Value, m: &FieldMapping) -> Option<String> {
    let base = m
        .url
        .as_ref()
        .and_then(|p| schema::extract_string(hit, p))?;
    if let Some(anchor_path) = &m.url_anchor {
        if let Some(anchor) = schema::extract_string(hit, anchor_path) {
            if !anchor.is_empty() {
                return Some(format!("{}#{}", base, anchor));
            }
        }
    }
    Some(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_never_splits_a_character() {
        let long = format!("{}è{}", "a".repeat(199), "b".repeat(20));
        assert_eq!(truncate(long, 200), format!("{}...", "a".repeat(199)));
        assert_eq!(truncate("a".repeat(201), 200).len(), 203);
        assert_eq!(truncate("caffè".to_string(), 200), "caffè");
    }
}
