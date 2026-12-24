use crate::cli::{ExportArgs, OutputFormat};
use crate::context::AppContext;
use crate::error::{AppError, AppResult};
use crate::registry::{AlgoliaIndex, Registry};
use crate::search;
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::io::Write;

pub async fn run(ctx: &AppContext, args: &ExportArgs) -> AppResult<()> {
    let reg = Registry::load(&ctx.registry_path)?;

    let site = reg
        .get_site(&args.site)
        .ok_or_else(|| AppError::SiteNotFound {
            name: args.site.clone(),
            suggestion: Some("run 'algosearch ls' to see registered sites".to_string()),
        })?;

    let index = if let Some(idx_name) = &args.index {
        site.indices
            .iter()
            .find(|i| i.index_name == *idx_name)
            .ok_or_else(|| AppError::SearchFailed {
                message: format!("index '{}' not found for site '{}'", idx_name, args.site),
                suggestion: None,
            })?
    } else {
        site.indices
            .iter()
            .find(|i| i.is_default)
            .or(site.indices.first())
            .ok_or_else(|| AppError::SearchFailed {
                message: format!("no indices found for site '{}'", args.site),
                suggestion: Some(format!("try: algosearch refresh {}", args.site)),
            })?
    };

    // Parse requested fields
    let fields: Option<Vec<&str>> = args
        .fields
        .as_ref()
        .map(|f| f.split(',').map(|s| s.trim()).collect());

    // Base filters from CLI
    let base_filters: Vec<String> = args
        .filters
        .iter()
        .map(|f| format!("{}:{}", f.key, f.value))
        .collect();

    let out: Box<dyn Write> =
        if let Some(path) = &args.output {
            Box::new(OutputFile::open(path).map_err(|e| {
                AppError::Other(format!("cannot create output file '{}': {}", path, e))
            })?)
        } else {
            Box::new(std::io::stdout().lock())
        };

    let mut export = Export {
        client: &ctx.http_client,
        index,
        fields: fields.as_deref(),
        batch_size: args.batch_size.clamp(1, 20),
        writer: RecordWriter::new(out, args.format.clone(), fields.as_deref()),
        seen: HashSet::new(),
        api_calls: 0,
        cut: Vec::new(),
    };

    let result = export
        .run(&base_filters, args.partition_by.as_deref())
        .await;
    if let Err(e) = result {
        return Err(if args.output.is_none() && export.writer.started {
            AppError::AfterOutput(Box::new(e))
        } else {
            e
        });
    }

    eprintln!(
        "Done: {} records exported in {} API calls",
        export.seen.len(),
        export.api_calls
    );
    if let Some(path) = &args.output {
        eprintln!("Output: {}", path);
    }

    Ok(())
}

struct Export<'a> {
    client: &'a reqwest::Client,
    index: &'a AlgoliaIndex,
    fields: Option<&'a [&'a str]>,
    batch_size: usize,
    writer: RecordWriter<'a>,
    /// objectIDs already written: a record can be in several partitions.
    seen: HashSet<String>,
    api_calls: usize,
    /// Queries that match more records than Algolia returns: name, records, returned.
    cut: Vec<(String, u64, u64)>,
}

/// A set of records read with one search query.
struct Partition {
    name: String,
    filters: Vec<String>,
}

impl Export<'_> {
    /// Write every record, or fail when some cannot be read.
    async fn run(&mut self, filters: &[String], partition_by: Option<&str>) -> AppResult<()> {
        if self.browse(filters).await? {
            return self.writer.finish();
        }
        eprintln!("The API key cannot browse the index: exporting with search queries.");

        let total = match partition_by {
            Some(attribute) => self.search_partitions(filters, attribute).await?,
            None => {
                let all = Partition {
                    name: "all records".to_string(),
                    filters: filters.to_vec(),
                };
                self.search(vec![all]).await?
            }
        };
        self.writer.finish()?;

        let exported = self.seen.len() as u64;
        if exported >= total {
            return Ok(());
        }
        for (name, records, returned) in self.cut.iter().take(10) {
            eprintln!("  {name}: only {returned} of {records} records returned");
        }
        if self.cut.len() > 10 {
            eprintln!("  ... and {} more", self.cut.len() - 10);
        }
        Err(AppError::ExportIncomplete {
            exported,
            total,
            suggestion: Some(match partition_by {
                Some(_) => "use --partition-by with an attribute that has smaller groups, split the export with --filter, or register a key with the browse ACL".to_string(),
                None => "use --partition-by <facet attribute>, or register a key with the browse ACL".to_string(),
            }),
        })
    }

    /// Read the index with the browse endpoint, which has no limit on the number
    /// of records. Returns false when the key is not allowed to use it.
    async fn browse(&mut self, filters: &[String]) -> AppResult<bool> {
        let mut cursor: Option<String> = None;
        loop {
            let page = search::browse(
                self.client,
                self.index,
                filters,
                self.fields,
                cursor.as_deref(),
            )
            .await;
            self.api_calls += 1;
            let page = match page {
                Err(AppError::AlgoliaApi {
                    status: 401 | 403, ..
                }) if cursor.is_none() => return Ok(false),
                page => page?,
            };
            self.add(&page.hits)?;
            if page.cursor.is_none() {
                return Ok(true);
            }
            cursor = page.cursor;
            self.progress();
        }
    }

    /// Search one partition per value of the attribute, then the records that no
    /// partition returned. Returns the number of records that match the filters.
    async fn search_partitions(&mut self, filters: &[String], attribute: &str) -> AppResult<u64> {
        eprintln!("Discovering partitions via facet '{attribute}'...");
        let facets = search::fetch_facets(
            self.client,
            self.index,
            attribute,
            search::MAX_FACET_VALUES,
            filters,
        )
        .await?;
        self.api_calls += 1;
        eprintln!(
            "Found {} partitions ({} total records)",
            facets.values.len(),
            facets.nb_hits
        );
        if facets.values.is_empty() && facets.nb_hits > 0 {
            eprintln!("warning: '{attribute}' has no facet values, is it one of the attributes for faceting?");
        }

        let with = |filter: String| [filters, &[filter]].concat();
        let partitions = facets
            .values
            .iter()
            .map(|(value, _)| Partition {
                name: format!("{attribute}:{value}"),
                filters: with(facet_filter(attribute, value)),
            })
            .collect();
        self.search(partitions).await?;

        if (self.seen.len() as u64) < facets.nb_hits {
            // Records without the attribute, or with a value past the first 1000.
            let mut rest = filters.to_vec();
            rest.extend(
                facets
                    .values
                    .iter()
                    .map(|(value, _)| format!("{attribute}:-{}", escape_minus(value))),
            );
            let rest = Partition {
                name: format!("records without a listed '{attribute}'"),
                filters: rest,
            };
            match self.search(vec![rest]).await {
                // The missing records are counted by the caller.
                Err(e @ AppError::AlgoliaApi { .. }) => {
                    eprintln!("warning: cannot read the records without '{attribute}': {e}");
                }
                other => {
                    other?;
                }
            }
        }
        Ok(facets.nb_hits)
    }

    /// Read all the pages that Algolia returns for each partition. Returns the
    /// sum of the records that match.
    async fn search(&mut self, partitions: Vec<Partition>) -> AppResult<u64> {
        let mut matching = vec![0u64; partitions.len()];
        let mut returned = vec![0u64; partitions.len()];
        let mut queue: VecDeque<(usize, u32)> = (0..partitions.len()).map(|i| (i, 0)).collect();

        while !queue.is_empty() {
            let batch: Vec<(usize, u32)> =
                queue.drain(..self.batch_size.min(queue.len())).collect();
            let queries: Vec<search::MultiQueryRequest> = batch
                .iter()
                .map(|&(i, page)| search::MultiQueryRequest {
                    index_name: self.index.index_name.clone(),
                    params: search::build_export_params(&partitions[i].filters, page, self.fields),
                })
                .collect();
            let answer = search::multi_query(self.client, self.index, &queries).await?;
            self.api_calls += 1;
            if answer.results.len() != batch.len() {
                return Err(AppError::SearchFailed {
                    message: format!(
                        "{} answers for {} queries",
                        answer.results.len(),
                        batch.len()
                    ),
                    suggestion: None,
                });
            }

            for (&(i, page), result) in batch.iter().zip(&answer.results) {
                self.add(&result.hits)?;
                returned[i] += result.hits.len() as u64;
                if page == 0 {
                    matching[i] = result.nb_hits;
                    let pages = result.nb_pages.unwrap_or(1) as u32;
                    queue.extend((1..pages).map(|p| (i, p)));
                }
            }
            self.progress();
        }

        for (i, partition) in partitions.into_iter().enumerate() {
            if returned[i] < matching[i] {
                self.cut.push((partition.name, matching[i], returned[i]));
            }
        }
        Ok(matching.iter().sum())
    }

    fn add(&mut self, hits: &[serde_json::Value]) -> AppResult<()> {
        for hit in hits {
            let id = hit.get("objectID").and_then(|v| v.as_str()).unwrap_or("");
            if !id.is_empty() && self.seen.insert(id.to_string()) {
                self.writer.write(hit)?;
            }
        }
        Ok(())
    }

    fn progress(&self) {
        if self.api_calls.is_multiple_of(10) || self.api_calls <= 2 {
            eprintln!(
                "  {} API calls, {} records exported...",
                self.api_calls,
                self.seen.len()
            );
        }
    }
}

/// The facet filter that selects one value. A leading minus means "not", so a
/// value that starts with one is escaped.
fn facet_filter(attribute: &str, value: &str) -> String {
    format!("{attribute}:{}", escape_minus(value))
}

fn escape_minus(value: &str) -> String {
    if value.starts_with('-') {
        format!("\\{value}")
    } else {
        value.to_string()
    }
}

/// The `--output` file. An existing one is emptied by the first write or flush,
/// so an export that fails before it has any record does not erase the last one.
struct OutputFile {
    file: std::fs::File,
    emptied: bool,
}

impl OutputFile {
    fn open(path: &str) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        // A pipe or a device has no length to reset.
        let emptied = !file.metadata()?.is_file();
        Ok(OutputFile { file, emptied })
    }

    fn empty_once(&mut self) -> std::io::Result<()> {
        if !self.emptied {
            self.file.set_len(0)?;
            self.emptied = true;
        }
        Ok(())
    }
}

impl Write for OutputFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.empty_once()?;
        self.file.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.empty_once()?;
        self.file.flush()
    }
}

/// Writes records in the chosen format. Call `finish` after the last one.
struct RecordWriter<'a> {
    out: Box<dyn Write + 'a>,
    format: OutputFormat,
    fields: Option<&'a [&'a str]>,
    /// Something was written to `out`.
    started: bool,
    /// CSV records without `--fields`: the header needs the attributes of all of
    /// them, so they are written at the end.
    held: Vec<serde_json::Value>,
}

impl<'a> RecordWriter<'a> {
    fn new(out: Box<dyn Write + 'a>, format: OutputFormat, fields: Option<&'a [&'a str]>) -> Self {
        RecordWriter {
            out,
            format,
            fields,
            started: false,
            held: Vec::new(),
        }
    }

    fn write(&mut self, hit: &serde_json::Value) -> AppResult<()> {
        match (&self.format, self.fields) {
            (OutputFormat::Csv, Some(fields)) => {
                if !self.started {
                    self.csv_line(fields.iter().map(|f| f.to_string()))?;
                }
                self.csv_line(fields.iter().map(|f| extract_flat_value(hit, f)))
            }
            (OutputFormat::Csv, None) => {
                self.held.push(strip_internal(hit));
                Ok(())
            }
            (format, fields) => {
                let before = match format {
                    OutputFormat::Jsonl => "",
                    _ if self.started => ",\n",
                    _ => "[\n",
                };
                let after = match format {
                    OutputFormat::Jsonl => "\n",
                    _ => "",
                };
                let record = match fields {
                    Some(fields) => filter_fields(hit, fields),
                    None => strip_internal(hit),
                };
                self.started = true;
                write!(self.out, "{before}{record}{after}")?;
                Ok(())
            }
        }
    }

    fn finish(&mut self) -> AppResult<()> {
        match (&self.format, self.fields) {
            (OutputFormat::Json, _) => {
                let end = if self.started { "\n]\n" } else { "[]\n" };
                self.started = true;
                self.out.write_all(end.as_bytes())?;
            }
            (OutputFormat::Csv, Some(fields)) if !self.started => {
                self.csv_line(fields.iter().map(|f| f.to_string()))?;
            }
            (OutputFormat::Csv, None) => {
                let held = std::mem::take(&mut self.held);
                let header: BTreeSet<&str> = held
                    .iter()
                    .filter_map(|record| record.as_object())
                    .flat_map(|record| record.keys().map(String::as_str))
                    .collect();
                if !header.is_empty() {
                    self.csv_line(header.iter().map(|f| f.to_string()))?;
                    for record in &held {
                        self.csv_line(header.iter().map(|f| extract_flat_value(record, f)))?;
                    }
                }
            }
            _ => {}
        }
        self.out.flush()?;
        Ok(())
    }

    fn csv_line(&mut self, values: impl Iterator<Item = String>) -> AppResult<()> {
        let line: Vec<String> = values.map(|v| csv_escape(&v)).collect();
        self.started = true;
        writeln!(self.out, "{}", line.join(","))?;
        Ok(())
    }
}

/// Find an attribute by name, or by path when the name has dots.
fn lookup<'v>(hit: &'v serde_json::Value, path: &str) -> Option<&'v serde_json::Value> {
    hit.get(path)
        .or_else(|| path.split('.').try_fold(hit, |value, key| value.get(key)))
}

/// Extract a value from a JSON hit, flattening to a string for CSV.
fn extract_flat_value(hit: &serde_json::Value, path: &str) -> String {
    match lookup(hit, path) {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(other) => other.to_string(), // Arrays/objects as JSON string
    }
}

/// Escape a value for CSV output.
fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Filter a hit to only include specified fields.
fn filter_fields(hit: &serde_json::Value, fields: &[&str]) -> serde_json::Value {
    fields
        .iter()
        .filter_map(|field| Some((field.to_string(), lookup(hit, field)?.clone())))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Strip Algolia internal fields from a hit.
fn strip_internal(hit: &serde_json::Value) -> serde_json::Value {
    let mut cleaned = hit.clone();
    if let Some(obj) = cleaned.as_object_mut() {
        obj.retain(|k, _| !k.starts_with('_') && k != "objectID");
    }
    cleaned
}
