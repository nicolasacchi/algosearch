use crate::cli::SearchArgs;
use crate::context::AppContext;
use crate::display;
use crate::error::{AppError, AppResult};
use crate::registry::{AlgoliaIndex, Registry};
use crate::search::{self, SearchHit, SearchResponse};

pub async fn run(ctx: &AppContext, args: &SearchArgs) -> AppResult<()> {
    let (site_opt, query) = args.resolve().map_err(AppError::Other)?;

    let reg = Registry::load(&ctx.registry_path)?;

    if args.all {
        return search_all(ctx, &reg, query, args).await;
    }

    let site_name = site_opt.unwrap();
    let site = reg
        .get_site(site_name)
        .ok_or_else(|| AppError::SiteNotFound {
            name: site_name.to_string(),
            suggestion: Some("run 'algosearch ls' to see registered sites".to_string()),
        })?;

    let index = if let Some(idx_name) = &args.index {
        site.indices
            .iter()
            .find(|i| i.index_name == *idx_name)
            .ok_or_else(|| AppError::SearchFailed {
                message: format!("index '{}' not found for site '{}'", idx_name, site_name),
                suggestion: Some(format!(
                    "available indices: {}",
                    site.indices
                        .iter()
                        .map(|i| i.index_name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
            })?
    } else {
        site.indices
            .iter()
            .find(|i| i.is_default)
            .or(site.indices.first())
            .ok_or_else(|| AppError::SearchFailed {
                message: format!("no indices found for site '{}'", site_name),
                suggestion: Some(format!("try: algosearch refresh {}", site_name)),
            })?
    };

    let filters: Vec<(String, String)> = args
        .filters
        .iter()
        .map(|f| (f.key.clone(), f.value.clone()))
        .collect();

    if args.all_pages {
        return search_all_pages(ctx, site_name, index, query, &filters).await;
    }

    let raw = search::search_algolia_paged(
        &ctx.http_client,
        &index.app_id,
        &index.api_key,
        &index.index_name,
        query,
        &filters,
        ctx.max_results,
        args.page,
    )
    .await;

    match raw {
        Ok(raw) => {
            let include_raw = ctx.presenter.is_json();
            let results: Vec<SearchHit> = raw
                .hits
                .iter()
                .map(|h| search::convert_hit(h, index.field_mapping.as_ref(), include_raw))
                .collect();
            let response = SearchResponse {
                site: site_name.to_string(),
                query: query.to_string(),
                total_hits: raw.nb_hits,
                results,
            };
            ctx.presenter
                .success(&response, display::format_search_results);
        }
        Err(AppError::AlgoliaApi { status: 403, .. }) => {
            if let Some(answer) = ctx
                .presenter
                .prompt("Credentials may have expired. Re-discover now? [y/N] ")
            {
                if answer.to_lowercase() == "y" {
                    eprintln!("Run: algosearch refresh {}", site_name);
                }
            }
            return Err(AppError::AlgoliaApi {
                status: 403,
                message: "forbidden — API key may have expired".to_string(),
                suggestion: Some(format!("try: algosearch refresh {}", site_name)),
            });
        }
        Err(e) => return Err(e),
    }

    Ok(())
}

async fn search_all(
    ctx: &AppContext,
    reg: &Registry,
    query: &str,
    args: &SearchArgs,
) -> AppResult<()> {
    if reg.sites.is_empty() {
        return Err(AppError::SearchFailed {
            message: "no sites registered".to_string(),
            suggestion: Some("run 'algosearch add <URL>' to register a site".to_string()),
        });
    }

    let filters: Vec<(String, String)> = args
        .filters
        .iter()
        .map(|f| (f.key.clone(), f.value.clone()))
        .collect();

    let is_json = ctx.presenter.is_json();
    let mut handles = Vec::new();
    let mut failures: Vec<(String, AppError)> = Vec::new();

    for (name, site) in &reg.sites {
        if let Some(index) = site
            .indices
            .iter()
            .find(|i| i.is_default)
            .or(site.indices.first())
        {
            let client = ctx.http_client.clone();
            let app_id = index.app_id.clone();
            let api_key = index.api_key.clone();
            let index_name = index.index_name.clone();
            let field_mapping = index.field_mapping.clone();
            let query = query.to_string();
            let filters = filters.clone();
            let max_results = ctx.max_results;

            let handle = tokio::spawn(async move {
                let result = search::search_algolia(
                    &client,
                    &app_id,
                    &api_key,
                    &index_name,
                    &query,
                    &filters,
                    max_results,
                )
                .await;
                (field_mapping, result)
            });
            handles.push((name.clone(), handle));
        } else {
            failures.push((
                name.clone(),
                AppError::Other(format!("no indices, try: algosearch refresh {name}")),
            ));
        }
    }

    let mut all_responses: Vec<SearchResponse> = Vec::new();
    for (site_name, handle) in handles {
        let (field_mapping, raw) = match handle.await {
            Ok((field_mapping, Ok(raw))) => (field_mapping, raw),
            Ok((_, Err(e))) => {
                failures.push((site_name, e));
                continue;
            }
            Err(e) => {
                failures.push((site_name, AppError::Other(e.to_string())));
                continue;
            }
        };
        let results: Vec<SearchHit> = raw
            .hits
            .iter()
            .map(|h| search::convert_hit(h, field_mapping.as_ref(), is_json))
            .collect();
        all_responses.push(SearchResponse {
            site: site_name,
            query: query.to_string(),
            total_hits: raw.nb_hits,
            results,
        });
    }

    for line in report_failures(failures, all_responses.len())? {
        eprintln!("{line}");
    }

    ctx.presenter.success(&all_responses, |responses| {
        responses
            .iter()
            .map(display::format_search_results)
            .collect::<Vec<_>>()
            .join("\n")
    });

    Ok(())
}

/// The sites that failed in a search over all sites: one stderr line each, or
/// one error that names them all when no site answered.
fn report_failures(
    mut failures: Vec<(String, AppError)>,
    answered: usize,
) -> AppResult<Vec<String>> {
    failures.sort_by(|a, b| a.0.cmp(&b.0));
    let lines: Vec<String> = failures
        .iter()
        .map(|(site, e)| format!("site '{site}': {e}"))
        .collect();
    if answered == 0 && !lines.is_empty() {
        return Err(AppError::SearchFailed {
            message: format!("no site answered: {}", lines.join("; ")),
            suggestion: Some("run 'algosearch doctor' to check the registered sites".to_string()),
        });
    }
    Ok(lines
        .into_iter()
        .map(|line| format!("warning: {line}"))
        .collect())
}

#[allow(unused_assignments)]
async fn search_all_pages(
    ctx: &AppContext,
    site_name: &str,
    index: &AlgoliaIndex,
    query: &str,
    filters: &[(String, String)],
) -> AppResult<()> {
    let include_raw = ctx.presenter.is_json();
    let mut all_results: Vec<SearchHit> = Vec::new();
    let mut total_hits: u64 = 0;
    let mut page: u32 = 0;

    loop {
        let raw = search::search_algolia_paged(
            &ctx.http_client,
            &index.app_id,
            &index.api_key,
            &index.index_name,
            query,
            filters,
            ctx.max_results,
            page,
        )
        .await?;

        total_hits = raw.nb_hits;
        if raw.hits.is_empty() {
            break;
        }

        let results: Vec<SearchHit> = raw
            .hits
            .iter()
            .map(|h| search::convert_hit(h, index.field_mapping.as_ref(), include_raw))
            .collect();
        all_results.extend(results);

        let nb_pages = raw.nb_pages.unwrap_or(1);
        page += 1;
        if page as u64 >= nb_pages {
            break;
        }

        eprintln!(
            "  page {}/{} ({} results so far)...",
            page,
            nb_pages,
            all_results.len()
        );
    }

    if (all_results.len() as u64) < total_hits {
        eprintln!(
            "note: {} of {} hits, Algolia does not return more for one query; narrow it with --filter",
            all_results.len(),
            total_hits
        );
    }

    let response = SearchResponse {
        site: site_name.to_string(),
        query: query.to_string(),
        total_hits,
        results: all_results,
    };
    ctx.presenter
        .success(&response, display::format_search_results);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(site: &str) -> (String, AppError) {
        (site.to_string(), AppError::Other("timed out".to_string()))
    }

    #[test]
    fn partial_failures_are_reported_and_do_not_fail_the_search() {
        let lines = report_failures(vec![failure("b"), failure("a")], 1).unwrap();
        assert_eq!(
            lines,
            [
                "warning: site 'a': timed out",
                "warning: site 'b': timed out"
            ]
        );
        assert!(report_failures(vec![], 2).unwrap().is_empty());
    }

    #[test]
    fn the_search_fails_when_no_site_answered() {
        let err = report_failures(vec![failure("b"), failure("a")], 0).unwrap_err();
        assert_eq!(
            err.to_string(),
            "search failed: no site answered: site 'a': timed out; site 'b': timed out"
        );
    }
}
