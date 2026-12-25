//! Runs `algosearch export` and the other commands that read lists against a fake Algolia server on a local port.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone)]
struct FakeIndex {
    records: Vec<Value>,
    can_browse: bool,
    /// Status of the queries that exclude facet values.
    exclusion_fails: bool,
    /// Every request is answered with 404.
    missing: bool,
}

/// `paginationLimitedTo` of the fake index.
const LIMIT: usize = 1000;

impl FakeIndex {
    fn new(records: Vec<Value>) -> Self {
        FakeIndex {
            records,
            can_browse: false,
            exclusion_fails: false,
            missing: false,
        }
    }

    fn matching(&self, filters: &Value) -> Vec<Value> {
        let has = |record: &Value, attribute: &str, value: &str| match &record[attribute] {
            Value::Array(values) => values.iter().any(|v| v == value),
            v => v == value,
        };
        self.records
            .iter()
            .filter(|record| {
                filters.as_array().into_iter().flatten().all(|filter| {
                    let (attribute, value) = filter.as_str().unwrap().split_once(':').unwrap();
                    match value.strip_prefix('-') {
                        Some(value) => {
                            !has(record, attribute, value.strip_prefix('\\').unwrap_or(value))
                        }
                        None => has(record, attribute, value.strip_prefix('\\').unwrap_or(value)),
                    }
                })
            })
            .cloned()
            .collect()
    }

    fn search(&self, params: &Value) -> Value {
        // Deduplication and rules hide records unless the query turns them off.
        if params["query"] == "" {
            assert_eq!(params["distinct"], json!(false));
            assert_eq!(params["enableRules"], json!(false));
        }
        let found = self.matching(&params["facetFilters"]);
        let size = params["hitsPerPage"].as_u64().unwrap() as usize;
        let page = params["page"].as_u64().unwrap_or(0) as usize;
        let reachable = found.len().min(LIMIT);
        let hits: Vec<&Value> = found[..reachable]
            .iter()
            .skip(page * size)
            .take(size)
            .collect();
        let mut facets = json!({});
        for attribute in params["facets"].as_array().into_iter().flatten() {
            let attribute = attribute.as_str().unwrap();
            for record in &found {
                let values = match &record[attribute] {
                    Value::Array(values) => values.clone(),
                    Value::Null => vec![],
                    v => vec![v.clone()],
                };
                for value in values {
                    let count = &mut facets[attribute][value.as_str().unwrap()];
                    *count = json!(count.as_u64().unwrap_or(0) + 1);
                }
            }
        }
        json!({
            "hits": hits, "nbHits": found.len(), "page": page, "facets": facets,
            "nbPages": if size == 0 { 0 } else { reachable.div_ceil(size) },
        })
    }

    fn answer(&self, path: &str, body: &Value) -> (u16, Value) {
        if self.missing {
            return (404, json!({"message": "Index does not exist"}));
        }
        match path {
            "/1/indexes/products/browse" => {
                if !self.can_browse {
                    return (
                        403,
                        json!({"message": "Method not allowed with this API key"}),
                    );
                }
                let from: usize = body["cursor"].as_str().map_or(0, |c| c.parse().unwrap());
                let found = self.matching(&body["facetFilters"]);
                let to = (from + 1000).min(found.len());
                let mut page = json!({"hits": found[from..to], "nbHits": found.len()});
                if to < found.len() {
                    page["cursor"] = json!(to.to_string());
                }
                (200, page)
            }
            "/1/indexes/products/query" => (200, self.search(body)),
            "/1/indexes/*/queries" => {
                let mut results = Vec::new();
                for request in body["requests"].as_array().unwrap() {
                    let mut params = json!({});
                    let raw = request["params"].as_str().unwrap();
                    for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
                        params[&*key] = serde_json::from_str(&value).unwrap_or(json!(value));
                    }
                    if self.exclusion_fails && params["facetFilters"].to_string().contains(":-") {
                        return (400, json!({"message": "too many filters"}));
                    }
                    results.push(self.search(&params));
                }
                (200, json!({ "results": results }))
            }
            _ => (404, json!({"message": path})),
        }
    }

    fn serve(self) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split(' ').nth(1).unwrap().to_string();
                let mut length = 0;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    let header = line.trim().to_ascii_lowercase();
                    if header.is_empty() {
                        break;
                    }
                    if let Some(n) = header.strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let (status, answer) = self.answer(&path, &serde_json::from_slice(&body).unwrap());
                let answer = answer.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                )
                .unwrap();
            }
        });
        url
    }
}

fn export(index: FakeIndex, args: &[&str]) -> Output {
    run(index, &[&["export", "shop"], args].concat())
}

fn run(index: FakeIndex, args: &[&str]) -> Output {
    let (mut command, home) = command(index, args);
    let output = command.output().unwrap();
    std::fs::remove_dir_all(&home).unwrap();
    output
}

/// The command, ready to run, and its temporary home directory.
fn command(index: FakeIndex, args: &[&str]) -> (Command, PathBuf) {
    static RUN: AtomicUsize = AtomicUsize::new(0);
    let home = std::env::temp_dir().join(format!(
        "algosearch-export-{}-{}",
        std::process::id(),
        RUN.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(home.join("algosearch")).unwrap();
    let registry = json!({"version": 1, "sites": {"shop": {
        "url": "https://shop.example", "name": "shop", "discovery_method": "manual",
        "discovered_at": "2026-01-01T00:00:00Z", "last_verified": "2026-01-01T00:00:00Z",
        "indices": [{"app_id": "TESTAPP", "api_key": "not-a-real-key",
                     "index_name": "products", "is_default": true}]
    }}});
    std::fs::write(home.join("algosearch/sites.json"), registry.to_string()).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_algosearch"));
    command
        .arg("--json")
        .args(args)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("ALGOSEARCH_BASE_URL", index.serve())
        .env("NO_PROXY", "127.0.0.1");
    (command, home)
}

/// `count` records with the given extra attributes and a unique `n`.
fn records(from: usize, count: usize, attributes: Value) -> Vec<Value> {
    (from..from + count)
        .map(|n| {
            let mut record = attributes.clone();
            record["objectID"] = json!(format!("id-{n}"));
            record["n"] = json!(n);
            record
        })
        .collect()
}

/// The sorted `n` of every line of a JSONL export.
fn exported(output: &Output) -> Vec<u64> {
    let mut ns: Vec<u64> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| {
            let record: Value = serde_json::from_str(line).expect("only records on stdout");
            record["n"].as_u64().expect("only records on stdout")
        })
        .collect();
    ns.sort();
    ns
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

#[test]
fn browse_exports_every_record() {
    let mut index = FakeIndex::new(records(0, 2500, json!({"brand": "Acme"})));
    index.can_browse = true;
    for args in [&[][..], &["--partition-by", "brand"]] {
        let output = export(index.clone(), args);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(exported(&output), (0..2500).collect::<Vec<u64>>());
    }
}

#[test]
fn an_export_to_a_closed_pipe_ends_quietly() {
    let mut index = FakeIndex::new(records(0, 5000, json!({"text": "x".repeat(100)})));
    index.can_browse = true;
    let (mut command, home) = command(index, &["export", "shop"]);
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    stdout.read_exact(&mut [0; 50]).unwrap();
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    std::fs::remove_dir_all(&home).unwrap();
    assert_eq!(stderr(&output), "");
    assert_eq!(output.status.code(), Some(141));
}

#[test]
fn partitions_include_records_without_the_attribute_and_negative_looking_values() {
    let mut all = records(0, 900, json!({"brand": "Acme"}));
    all.extend(records(900, 700, json!({"brand": ["Bolt", "Acme Pro"]})));
    all.extend(records(1600, 50, json!({"brand": "-20%"})));
    all.extend(records(1650, 300, json!({})));
    let output = export(FakeIndex::new(all), &["--partition-by", "brand"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(exported(&output), (0..1950).collect::<Vec<u64>>());
}

#[test]
fn a_partition_over_the_limit_is_an_error() {
    let mut all = records(0, 1200, json!({"brand": "Acme"}));
    all.extend(records(1200, 10, json!({"brand": "Bolt"})));
    let output = export(FakeIndex::new(all), &["--partition-by", "brand"]);
    assert_eq!(output.status.code(), Some(1));
    // What was read is still there, and the error is not mixed with it.
    assert_eq!(exported(&output).len(), 1010);
    let stderr = stderr(&output);
    assert!(stderr.contains("incomplete export: 1010 of 1210 records, 200 are missing"));
    assert!(stderr.contains("brand:Acme: only 1000 of 1200"), "{stderr}");
    assert!(!stderr.contains("Done"), "{stderr}");
}

#[test]
fn an_export_without_partitions_over_the_limit_is_an_error() {
    let output = export(FakeIndex::new(records(0, 1001, json!({}))), &[]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(exported(&output).len(), 1000);
    assert!(stderr(&output).contains("1 are missing"));

    let output = export(FakeIndex::new(records(0, 1000, json!({}))), &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(exported(&output).len(), 1000);
}

#[test]
fn records_without_the_attribute_that_cannot_be_read_are_counted() {
    let mut all = records(0, 5, json!({"brand": "Acme"}));
    all.extend(records(5, 2, json!({})));
    let mut index = FakeIndex::new(all);
    index.exclusion_fails = true;
    let output = export(index, &["--partition-by", "brand"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("5 of 7 records, 2 are missing"));
}

#[test]
fn filters_apply_to_the_expected_count() {
    let mut all = records(0, 4, json!({"brand": "Acme", "color": "red"}));
    all.extend(records(4, 3, json!({"brand": "Acme", "color": "blue"})));
    let args = ["--partition-by", "brand", "--filter", "color:red"];
    let output = export(FakeIndex::new(all), &args);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(exported(&output), [0, 1, 2, 3]);
}

fn uneven_records() -> FakeIndex {
    FakeIndex::new(vec![
        json!({"objectID": "1", "brand": "Acme", "name": "A, large", "price": 10}),
        json!({"objectID": "2", "name": "B", "price": 20, "_tags": ["x"]}),
        json!({"objectID": "3", "name": "C", "stock": {"rome": 1}}),
    ])
}

#[test]
fn csv_has_one_header_for_all_the_records() {
    let output = export(uneven_records(), &["--format", "csv"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "brand,name,price,stock\nAcme,\"A, large\",10,\n,B,20,\n,C,,\"{\"\"rome\"\":1}\"\n"
    );

    let args = ["--format", "csv", "--fields", "name,stock.rome"];
    let output = export(uneven_records(), &args);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "name,stock.rome\n\"A, large\",\nB,\nC,1\n"
    );
}

#[test]
fn json_is_one_document() {
    let output = export(uneven_records(), &["--format", "json", "--fields", "name"]);
    let document: Value = serde_json::from_slice(&output.stdout).expect("one JSON document");
    assert_eq!(
        document,
        json!([{"name": "A, large"}, {"name": "B"}, {"name": "C"}])
    );

    let output = export(FakeIndex::new(vec![]), &["--format", "json"]);
    let document: Value = serde_json::from_slice(&output.stdout).expect("one JSON document");
    assert_eq!(document, json!([]));
}

#[test]
fn cut_lists_are_noted_on_stderr() {
    let all: Vec<Value> = (0..1001)
        .map(|n| json!({"objectID": n.to_string(), "sku": format!("sku-{n}")}))
        .collect();
    let search = [
        "--max-results",
        "500",
        "search",
        "shop",
        "mug",
        "--all-pages",
    ];
    let output = run(FakeIndex::new(all.clone()), &search);
    assert!(stderr(&output).contains("1000 of 1001 hits"));
    let output = run(FakeIndex::new(all[..900].to_vec()), &search);
    assert!(!stderr(&output).contains("note:"), "{}", stderr(&output));

    let facets = ["facets", "shop", "sku", "--max-values"];
    let output = run(
        FakeIndex::new(all.clone()),
        &[&facets[..], &["10"]].concat(),
    );
    assert!(stderr(&output).contains("more may exist"));
    let output = run(
        FakeIndex::new(all[..9].to_vec()),
        &[&facets[..], &["10"]].concat(),
    );
    assert!(!stderr(&output).contains("note:"), "{}", stderr(&output));
}

/// `--no-cache` never did anything: it must not be accepted in silence.
#[test]
fn no_cache_is_not_a_flag() {
    let output = run(FakeIndex::new(vec![]), &["--no-cache", "ls"]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn a_failed_export_keeps_the_previous_file() {
    let path = std::env::temp_dir().join(format!("algosearch-output-{}", std::process::id()));
    let old = "old export, longer than the new one\n".repeat(20);
    std::fs::write(&path, &old).unwrap();
    let file = path.to_str().unwrap();

    // The index does not exist on the server: every request fails.
    let mut index = FakeIndex::new(vec![]);
    index.missing = true;
    let output = export(index, &["--output", file]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), old);

    // A complete export replaces it, also when there are no records.
    let output = export(uneven_records(), &["--fields", "name", "--output", file]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{\"name\":\"A, large\"}\n{\"name\":\"B\"}\n{\"name\":\"C\"}\n"
    );
    let output = export(FakeIndex::new(vec![]), &["--output", file]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    std::fs::remove_file(&path).unwrap();
}
