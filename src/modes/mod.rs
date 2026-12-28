//! Run modes: interactive TUI, headless, ACP and JSON-RPC (stdio / WebSocket).

mod acp;
mod headless;
mod interactive;
mod rpc;
mod rpc_ws;

use crate::prelude::*;

pub(crate) use acp::run_acp;
pub(crate) use headless::run_headless;
#[cfg(feature = "rpc")]
pub(crate) use headless::{handle_headless_approvals, log_events_until};
pub(crate) use interactive::run_interactive;
pub(crate) use rpc::run_rpc;
pub(crate) use rpc_ws::run_rpc_ws;

pub(crate) async fn run_with_prompt(cli: &Cli, prompt: Option<String>) -> anyhow::Result<()> {
    // `--root` names the project: relative paths, `run` commands and their redirections
    // resolve against it, so they match what the write confinement checks.
    if let Some(root) = &cli.root {
        let root = std::fs::canonicalize(root)
            .with_context(|| format!("failed to resolve --root '{}'", root.display()))?;
        std::env::set_current_dir(&root)
            .with_context(|| format!("failed to enter --root '{}'", root.display()))?;
    }
    let mut config =
        Config::load_raw(cli.root.as_deref()).context("failed to load configuration")?;
    if handle_untrusted_project(cli, &config) {
        config = Config::load_raw(cli.root.as_deref()).context("failed to load configuration")?;
    }
    if let Some(name) = &cli.model {
        config.model.get_or_insert_with(Default::default).name = Some(name.clone());
    }
    let refresh = config
        .model
        .as_ref()
        .and_then(|model| model.catalog_refresh)
        .unwrap_or(true);
    okeanos::model::list::prepare_startup(&config, refresh).await;
    let startup_warning = validate_startup_config(cli, &mut config)?;
    tracing::info!("configuration loaded");
    if refresh && std::env::var_os("OKEANOS_OFFLINE").is_none() {
        okeanos::model::catalog::spawn_background_refresh();
    }
    // Background `git fetch` so remote-tracking refs stay current while the
    // session runs inside a git repository. Best-effort: failures are logged
    // and never surface to the user.
    if let Some(git) = &config.git {
        okeanos::git::start_background_fetch(
            &cli.root
                .clone()
                .unwrap_or_else(|| std::path::PathBuf::from(".")),
            git,
        );
    }
    okeanos::tool::workspace::set_protect_secrets(
        config
            .permissions
            .as_ref()
            .and_then(|p| p.protect_secrets)
            .unwrap_or(true),
    );

    let mut write_roots = vec![
        cli.root
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from(".")),
    ];
    write_roots.extend(
        config
            .permissions
            .as_ref()
            .and_then(|p| p.extra_write_roots.as_ref())
            .into_iter()
            .flatten()
            .map(|r| std::path::PathBuf::from(shellexpand::tilde(r).as_ref())),
    );
    let perms = config.permissions.as_ref();
    {
        let project_dir = okeanos::config::trust::project_dir(cli.root.as_deref());
        let trusted = !config.project_trust.is_untrusted();
        let (rules, dropped) = okeanos::harness::exec_policy::load_all(&project_dir, trusted)
            .map_err(anyhow::Error::msg)
            .context("invalid exec-policy file")?;
        if dropped > 0 {
            eprintln!(
                "warning: ignored {dropped} `allow` rule(s) in the untrusted project's {} (run `okeanos trust` to enable)",
                okeanos::harness::exec_policy::FILE_NAME
            );
        }
        okeanos::harness::exec_policy::set_loaded(rules);
    }
    okeanos::tool::run_env::set_allowlist(perms.and_then(|p| p.env_allowlist.clone()));
    okeanos::tool::sandbox::set_policy(okeanos::tool::sandbox::SandboxPolicy {
        mode: perms
            .and_then(|p| p.sandbox.as_deref())
            .and_then(|m| m.parse().ok())
            .unwrap_or_default(),
        network: perms.and_then(|p| p.sandbox_network).unwrap_or(false),
        roots: write_roots.clone(),
    });
    okeanos::tool::workspace::set_roots(write_roots);
    {
        let model_config = config.clone();
        okeanos::harness::subagent::set_model_resolver(Arc::new(move |name| {
            build_named_model(&model_config, name)
        }));
    }

    match cli.mode() {
        Mode::Interactive => run_interactive(cli, &config, prompt, startup_warning).await,
        Mode::Headless => run_headless(cli, &config, prompt).await,
        Mode::Rpc => run_rpc(cli, &config, prompt).await,
        Mode::RpcWs => run_rpc_ws(cli, &config, prompt).await,
        Mode::Acp => run_acp(cli, &config).await,
    }
}

fn validate_startup_config(cli: &Cli, config: &mut Config) -> anyhow::Result<Option<String>> {
    let missing = config
        .model
        .as_ref()
        .and_then(|model| model.name.as_deref())
        .map(|name| {
            (
                name.to_string(),
                config.missing_required_model_capabilities(name),
            )
        });
    if cfg!(feature = "tui")
        && cli.mode() == Mode::Interactive
        && !cli.dry_run
        && let Some((name, missing)) = missing
        && !missing.is_empty()
    {
        let mut recovery = config.clone();
        let model = recovery.model.as_mut().expect("selected model exists");
        model.name = None;
        model.reasoning = None;
        recovery
            .validate()
            .context("configuration validation failed")?;
        *config = recovery;
        return Ok(Some(format!(
            "Cannot use selected model '{name}': missing {}. The provider may no longer list it, or its metadata could not be loaded. Choose a replacement with /model, or use /provider to save a new default. Your configuration has not been changed.",
            missing.join(" and ")
        )));
    }
    config
        .validate()
        .context("configuration validation failed")?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn unresolved_model() -> Config {
        Config {
            model: Some(okeanos::config::ModelSection {
                name: Some("retired-provider/model-no-longer-listed:free".into()),
                reasoning: Some("previously-supported-level".into()),
                ..Default::default()
            }),
            providers: std::collections::HashMap::from([(
                "default".into(),
                okeanos::config::ProviderSection {
                    base_url: Some("https://example.invalid/v1".into()),
                    api_key: Some("test-key".into()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        }
    }

    #[cfg(feature = "tui")]
    #[test]
    fn startup_recovers_missing_model_without_changing_provider_or_original_config() {
        let cli = Cli::try_parse_from(["okeanos"]).unwrap();
        let original = unresolved_model();
        let mut config = original.clone();
        let warning = validate_startup_config(&cli, &mut config).unwrap().unwrap();
        assert!(warning.contains("retired-provider/model-no-longer-listed:free"));
        assert!(warning.contains("/model"));
        assert!(warning.contains("/provider"));
        assert!(config.model.as_ref().unwrap().name.is_none());
        assert!(config.model.as_ref().unwrap().reasoning.is_none());
        assert_eq!(
            config.providers.get("default").unwrap().api_key,
            original.providers.get("default").unwrap().api_key
        );
        assert_eq!(
            config.providers.get("default").unwrap().base_url,
            original.providers.get("default").unwrap().base_url
        );
        assert!(original.model.as_ref().unwrap().name.is_some());
        config.validate().unwrap();
    }

    #[test]
    fn startup_keeps_noninteractive_and_dry_run_validation_strict() {
        for flag in ["--headless", "--rpc", "--acp", "--dry-run"] {
            let cli = Cli::try_parse_from(["okeanos", flag]).unwrap();
            let mut config = unresolved_model();
            let error = validate_startup_config(&cli, &mut config).unwrap_err();
            assert!(format!("{error:#}").contains("is missing context size"));
            assert!(config.model.as_ref().unwrap().name.is_some());
        }
    }

    #[cfg(feature = "tui")]
    #[test]
    fn startup_recovery_does_not_hide_other_configuration_errors() {
        let cli = Cli::try_parse_from(["okeanos"]).unwrap();
        let mut config = unresolved_model();
        config.providers.get_mut("default").unwrap().kind = Some("invalid-provider-kind".into());
        let error = validate_startup_config(&cli, &mut config).unwrap_err();
        assert!(format!("{error:#}").contains("kind must be 'openai-compatible'"));
        assert!(config.model.as_ref().unwrap().name.is_some());
    }

    #[test]
    fn startup_accepts_declared_capabilities_without_recovery() {
        let cli = Cli::try_parse_from(["okeanos"]).unwrap();
        let mut config = unresolved_model();
        let section = config.model.as_mut().unwrap();
        section.reasoning = None;
        section.capabilities = Some(okeanos::config::ModelCapabilitiesSection {
            max_context: Some(32768),
            tool_calling: Some(false),
            ..Default::default()
        });
        assert!(
            validate_startup_config(&cli, &mut config)
                .unwrap()
                .is_none()
        );
        assert!(config.model.as_ref().unwrap().name.is_some());
    }
}
