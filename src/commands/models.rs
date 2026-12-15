use crate::prelude::*;
use okeanos::model::catalog;
use okeanos::model::list;
use okeanos::model::registry;

/// `okeanos models update|show|listing`.
pub(crate) async fn cmd_models(
    cli: &okeanos::cli::Cli,
    action: &okeanos::cli::ModelsAction,
) -> anyhow::Result<()> {
    use okeanos::cli::ModelsAction;
    match action {
        ModelsAction::Update { out } => {
            let entries = catalog::fetch()
                .await
                .context("failed to fetch models.dev")?;
            let path = match out {
                Some(p) => p.clone(),
                None => catalog::cache_path().context("no cache directory available")?,
            };
            catalog::write_entries(&path, &entries)?;
            println!("Wrote {} models to {}", entries.len(), path.display());
        }
        ModelsAction::Show { name } => {
            let c = okeanos::model::classify_model(name);
            println!(
                "tier: {:?} (confidence {:.2}) - {}",
                c.tier, c.confidence, c.reason
            );
            match catalog::lookup(name) {
                Some(e) => {
                    println!(
                        "catalog: {} context={} max_output={} tools={} vision={} reasoning={} price=${}/{} per M",
                        e.id,
                        e.context,
                        e.max_output,
                        e.tool_calling,
                        e.vision,
                        e.reasoning,
                        e.input_per_million,
                        e.output_per_million
                    );
                    match e.coding_percentile {
                        Some(rank) => println!(
                            "coding rank: {rank:.2} (share of benchmarked models at or below it)"
                        ),
                        None => println!("coding rank: none (no benchmark results)"),
                    }
                }
                None => println!("catalog: not found (using name heuristics)"),
            }
            print_effective(cli, name, &c);
        }
        ModelsAction::Listing { name, refresh } => {
            let config = Config::load_raw(cli.root.as_deref())?;
            let (spec, model_id) = registry::resolve(&config, name);
            let Some(spec) = spec else {
                anyhow::bail!("no provider configured for model '{}'", name);
            };

            // Get the provider section for listing_fields (falling back to default `[provider]`
            // when the slash prefix is part of the model ID, e.g. OpenRouter `anthropic/...`).
            let provider_section = name
                .split_once('/')
                .and_then(|(prefix, _)| config.providers.get(prefix))
                .or(config.provider.as_ref());

            if *refresh {
                // Force refresh the listing
                let fields = provider_section.and_then(|s| s.listing_fields.clone());
                let body = list::fetch_listing_body(
                    spec.kind,
                    &spec.base_url,
                    &spec.api_key,
                    spec.socks5_proxy.as_deref(),
                    list::LIST_TIMEOUT,
                )
                .await
                .map_err(|e| anyhow::anyhow!("failed to fetch provider listing: {}", e))?;
                let entries = list::parse_model_entries(spec.kind, &body, fields.as_ref());
                list::write_cached_listing(&spec.base_url, &entries)
                    .context("failed to write cache")?;
                println!("Refreshed listing cache for {}", spec.base_url);
            }

            // Show cached entry
            if let Some(entry) = list::cached_entry(&spec.base_url, &model_id) {
                println!("provider: {}", spec.base_url);
                println!("model_id: {}", model_id);
                println!("cached entry:");
                println!("  id:              {}", entry.id);
                println!("  name:            {:?}", entry.name);
                println!("  context:         {:?}", entry.context);
                println!("  max_output:      {:?}", entry.max_output);
                println!("  tool_calling:    {:?}", entry.tool_calling);
                println!("  vision:          {:?}", entry.vision);
                println!("  reasoning:       {:?}", entry.reasoning);
                println!("  reasoning_levels: {:?}", entry.reasoning_levels);
                println!("  input_per_million:     {:?}", entry.input_per_million);
                println!("  output_per_million:    {:?}", entry.output_per_million);
                println!(
                    "  cache_read_per_million: {:?}",
                    entry.cache_read_per_million
                );
                println!(
                    "  cache_write_per_million: {:?}",
                    entry.cache_write_per_million
                );
            } else {
                println!(
                    "No cached entry found for model_id '{}' at provider '{}'",
                    model_id, spec.base_url
                );
                println!("Run with --refresh to fetch from provider API");
            }
        }
        ModelsAction::ResetTier { name } => {
            let reset = okeanos::model::profile::reset(name)
                .context("failed to reset learned model tier")?;
            if reset {
                println!("Reset learned tier for {name}");
            } else {
                println!("No learned tier stored for {name}");
            }
        }
    }
    Ok(())
}

/// Print the values the harness would use for `name`, and where each came from.
fn print_effective(
    cli: &okeanos::cli::Cli,
    name: &str,
    classification: &okeanos::model::ModelClassification,
) {
    use okeanos::model::ModelTier;
    use okeanos::tool::builtin::EditFormat;
    let config = Config::load_raw(cli.root.as_deref()).unwrap_or_default();
    let over = config.model_override(name);
    let src = |key: &str| format!("[models.\"{key}\"]");
    let pinned = config.model.as_ref().and_then(|m| m.tier.as_deref());

    let learned = okeanos::model::profile::load(name);
    let (tier, tier_src) = match (
        over.and_then(|(k, o)| o.tier.as_deref().map(|t| (k, t))),
        pinned,
    ) {
        (Some((k, t)), _) => (t.parse().unwrap_or(classification.tier), src(k)),
        (None, Some(t)) => (
            t.parse().unwrap_or(classification.tier),
            "config model.tier".into(),
        ),
        (None, None) => match learned {
            Some(l) if l.rank() < classification.tier.rank() => {
                (l, "learned profile (lowered at runtime)".to_string())
            }
            _ => (classification.tier, "classifier".to_string()),
        },
    };
    let tier: ModelTier = tier;

    println!("effective:");
    println!("  tier:             {tier} ({tier_src})");
    let (fmt, fmt_src) = match over.and_then(|(k, o)| o.edit_format.as_deref().map(|f| (k, f))) {
        Some((k, f)) => (f.to_string(), src(k)),
        None => (
            format!("{:?}", EditFormat::default_for_tier(tier)).to_lowercase(),
            "tier default".to_string(),
        ),
    };
    println!("  edit_format:      {fmt} ({fmt_src})");
    match over.and_then(|(k, o)| o.temperature.map(|t| (k, t))) {
        Some((k, t)) => println!("  temperature:      {t} ({})", src(k)),
        None => println!("  temperature:      tier default"),
    }
    match over.and_then(|(k, o)| o.tool_output_cap.map(|t| (k, t))) {
        Some((k, t)) => println!("  tool_output_cap:  {t} ({})", src(k)),
        None => println!("  tool_output_cap:  tier default"),
    }
    match over.and_then(|(k, o)| o.native_tools.map(|t| (k, t))) {
        Some((k, t)) => println!("  native_tools:     {t} ({})", src(k)),
        None => println!("  native_tools:     catalog/default"),
    }
    match over.and_then(|(k, o)| o.max_parallel_tools.map(|t| (k, t))) {
        Some((k, t)) => println!("  max_parallel:     {t} ({})", src(k)),
        None => println!("  max_parallel:     unlimited"),
    }
    match over.and_then(|(k, o)| o.verify_tiers.as_ref().map(|t| (k, t))) {
        Some((k, t)) => println!("  verify_tiers:     {} ({})", t.join(","), src(k)),
        None => println!("  verify_tiers:     [verify] section / small"),
    }
}
