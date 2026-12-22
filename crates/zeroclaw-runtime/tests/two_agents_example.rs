//! Checks what `examples/two-agents.toml` really grants, through the same
//! registry assembly the daemon uses.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;
use zeroclaw_api::runtime_traits::RuntimeAdapter;
use zeroclaw_config::platform::NativeRuntime;
use zeroclaw_config::policy::SecurityPolicy;
use zeroclaw_config::schema::{Config, DelegateExecutionMode};
use zeroclaw_memory::{Memory, NoneMemory};
use zeroclaw_runtime::tools::scoped::{ScopedAssembled, ScopedAssembly, ScopedToolRegistry};

fn example(tmp: &TempDir) -> Config {
    let mut config: Config =
        toml::from_str(include_str!("../../../examples/two-agents.toml")).expect("example parses");
    config.data_dir = tmp.path().join("data");
    config.config_path = tmp.path().join("config.toml");
    config
}

async fn assemble(config: &Config, alias: &str) -> ScopedAssembled {
    let security = Arc::new(SecurityPolicy::for_agent(config, alias).expect("agent has a policy"));
    let runtime: Arc<dyn RuntimeAdapter> = Arc::new(NativeRuntime::new());
    let memory: Arc<dyn Memory> = Arc::new(NoneMemory::new(alias));
    let built = zeroclaw_runtime::tools::all_tools_with_runtime(
        Arc::new(config.clone()),
        &security,
        config.risk_profile_for_agent(alias).expect("risk profile"),
        alias,
        Arc::clone(&runtime),
        memory,
        None,
        None,
        &config.browser,
        &config.http_request,
        &config.web_fetch,
        &security.workspace_dir,
        &config.agents,
        None,
        config,
        None,
        false,
        None,
        None,
        None,
        None,
    )
    .expect("tools build");
    ScopedToolRegistry::assemble(ScopedAssembly {
        config,
        agent_alias: alias,
        security: &security,
        built,
        skills: &[],
        runtime,
        caller_allowed: None,
        connect_mcp: false,
        connect_peripherals: false,
        exclude_memory: false,
        acp_delivery: false,
        list_deferred_mcp_specs: false,
        emit_assembly_logs: false,
        mcp_registry: None,
    })
    .await
}

fn names(assembled: &ScopedAssembled) -> BTreeSet<String> {
    assembled
        .registry
        .iter()
        .map(|tool| tool.name().to_string())
        .collect()
}

fn set(tools: &[&str]) -> BTreeSet<String> {
    tools.iter().map(|tool| (*tool).to_string()).collect()
}

#[tokio::test]
async fn each_agent_gets_exactly_its_tool_set() {
    let tmp = TempDir::new().unwrap();
    let mut config = example(&tmp);
    config.validate().expect("example is valid");
    // Off in the example until a search provider is chosen.
    config.web_search.enabled = true;
    assert_eq!(
        names(&assemble(&config, "operator").await),
        set(flux_tools::toolset::OPERATOR)
    );
    let mut research = set(flux_tools::toolset::RESEARCH);
    if !cfg!(feature = "tools-external") {
        research.remove("web_search_tool");
    }
    assert_eq!(names(&assemble(&config, "researcher").await), research);
}

#[test]
fn only_the_operator_delegates_and_the_researcher_keeps_its_own_tools() {
    let tmp = TempDir::new().unwrap();
    let config = example(&tmp);
    assert_eq!(
        config.delegate_target_mode("operator", "researcher"),
        Some(DelegateExecutionMode::Independent)
    );
    assert!(config.reachable_delegate_targets("researcher").is_empty());
}

#[tokio::test]
async fn the_operator_cannot_schedule_a_shell_command() {
    let tmp = TempDir::new().unwrap();
    let config = example(&tmp);
    let operator = assemble(&config, "operator").await;
    let cron_add = operator
        .registry
        .iter()
        .find(|tool| tool.name() == "cron_add")
        .expect("cron_add is granted");
    for command in ["echo ok", "ls", "curl https://example.com"] {
        let result = cron_add
            .execute(json!({
                "schedule": { "kind": "cron", "expr": "0 9 * * *" },
                "job_type": "shell",
                "command": command,
                "approved": true
            }))
            .await
            .expect("cron_add answers");
        assert!(!result.success, "{command} was scheduled");
        let error = result.error.unwrap_or_default();
        assert!(error.contains("security policy"), "{command}: {error}");
    }
}

#[test]
fn after_a_fallback_the_operator_cannot_change_anything() {
    let tmp = TempDir::new().unwrap();
    let config = example(&tmp);
    let allowed = SecurityPolicy::for_agent(&config, "operator")
        .unwrap()
        .fallback_model_tools
        .expect("the operator has the limit");
    for tool in ["cron_add", "cron_remove", "cron_update", "memory_store"] {
        assert!(!allowed.iter().any(|name| name == tool), "{tool}");
    }
    for tool in &allowed {
        assert!(
            flux_tools::toolset::OPERATOR.contains(&tool.as_str()),
            "{tool} is not an operator tool"
        );
    }
}
