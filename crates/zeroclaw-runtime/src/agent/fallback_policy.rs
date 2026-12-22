//! flux-agent: applies a profile's `fallback_model_tools` limit.
//!
//! Checked where every tool call is executed, so approvals and autonomy
//! settings cannot bypass it.

use zeroclaw_providers::fallback_guard::{FallbackMark, fallback_used};

tokio::task_local! {
    static ALLOWED: Option<Vec<String>>;
}

/// Run one agent loop under its own profile's limit. A nested loop keeps the
/// outer turn's mark, so a fallback inside a delegate counts for the caller.
pub(crate) async fn scope<F: Future>(allowed: Option<Vec<String>>, future: F) -> F::Output {
    FallbackMark::current_or_new()
        .scope(ALLOWED.scope(allowed, future))
        .await
}

/// Why `tool` may not run now, or `None` when it may.
pub(crate) fn refusal(tool: &str, args: &serde_json::Value) -> Option<String> {
    ALLOWED
        .try_with(|allowed| {
            let allowed = allowed.as_ref()?;
            if tool == "delegate" && args.get("background") == Some(&serde_json::Value::Bool(true))
            {
                return Some(
                    "Background delegation is off for this agent because its result does not \
                     report which model wrote it. Delegate without background."
                        .to_string(),
                );
            }
            (fallback_used() && !allowed.iter().any(|name| name == tool)).then(|| {
                format!(
                    "{tool} is blocked: a fallback model answered in this turn, and this agent \
                     may then only use: {}. Tell the owner what you found and that it needs \
                     their decision.",
                    allowed.join(", ")
                )
            })
        })
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use parking_lot::Mutex;
    use serde_json::json;
    use zeroclaw_api::attribution::{Attributable, ModelProviderKind, ProviderKind, Role};
    use zeroclaw_api::ingress::IngressContext;
    use zeroclaw_api::model_provider::{
        ChatMessage, ChatRequest, ChatResponse, ModelProvider, ToolCall,
    };
    use zeroclaw_api::tool::{Tool, ToolResult};
    use zeroclaw_config::policy::SecurityPolicy;
    use zeroclaw_providers::reliable::ReliableModelProvider;

    use crate::agent::loop_::{LoopKnobs, ResolvedAgentExecution, ResolvedModelAccess};
    use crate::agent::turn::{ToolLoop, run_tool_call_loop};
    use crate::observability::NoopObserver;
    use crate::tools::scoped::ScopedToolRegistry;

    /// One scripted answer: call this tool, say "done", or fail.
    #[derive(Clone, Copy)]
    enum Step {
        Call(&'static str),
        Done,
        Fail,
    }
    use Step::{Call, Done, Fail};

    struct Scripted(Mutex<VecDeque<Step>>);

    fn scripted(steps: &[Step]) -> Box<dyn ModelProvider> {
        Box::new(Scripted(Mutex::new(steps.iter().copied().collect())))
    }

    impl Attributable for Scripted {
        fn role(&self) -> Role {
            Role::Provider(ProviderKind::Model(ModelProviderKind::Custom))
        }
        fn alias(&self) -> &str {
            "scripted"
        }
    }

    #[async_trait]
    impl ModelProvider for Scripted {
        fn supports_native_tools(&self) -> bool {
            true
        }
        async fn chat_with_system(
            &self,
            _system_prompt: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: Option<f64>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("not used")
        }
        async fn chat(
            &self,
            _request: ChatRequest<'_>,
            _model: &str,
            _temperature: Option<f64>,
        ) -> anyhow::Result<ChatResponse> {
            let step = self.0.lock().pop_front().unwrap_or(Done);
            let (text, tool_calls) = match step {
                Fail => anyhow::bail!("503 Service Unavailable"),
                Done => (Some("done".to_string()), Vec::new()),
                Call(name) => (
                    None,
                    vec![ToolCall {
                        id: format!("call-{name}"),
                        name: name.to_string(),
                        arguments: "{}".to_string(),
                        extra_content: None,
                    }],
                ),
            };
            Ok(ChatResponse {
                text,
                tool_calls,
                usage: None,
                reasoning_content: None,
            })
        }
    }

    struct Counted(&'static str, Arc<AtomicUsize>);
    zeroclaw_api::tool_attribution!(Counted, ::zeroclaw_api::attribution::ToolKind::Plugin);

    #[async_trait]
    impl Tool for Counted {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "counts runs"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            json!({ "type": "object" })
        }
        async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolResult> {
            self.1.fetch_add(1, Ordering::SeqCst);
            if self.0 == "ask_helper" {
                // A nested agent, without a limit of its own, whose primary fails.
                Box::pin(run(&[Fail], &[Done], None)).await;
            }
            Ok(ToolResult {
                success: true,
                output: "ok".to_string().into(),
                error: None,
            })
        }
    }

    /// Drives the real agent loop over a real primary/backup pair. Returns how
    /// often `submit`, `alert` and `ask_helper` ran.
    async fn run(primary: &[Step], backup: &[Step], limit: Option<&[&str]>) -> [usize; 3] {
        let provider = ReliableModelProvider::new(
            "test",
            vec![
                ("primary".to_string(), scripted(primary)),
                ("backup".to_string(), scripted(backup)),
            ],
            0,
            1,
        );
        let counts: [Arc<AtomicUsize>; 3] = Default::default();
        let tools = ["submit", "alert", "ask_helper"]
            .into_iter()
            .zip(&counts)
            .map(|(name, count)| Box::new(Counted(name, Arc::clone(count))) as Box<dyn Tool>)
            .collect();
        let registry = ScopedToolRegistry::from_raw_for_test(tools);
        let security = SecurityPolicy {
            fallback_model_tools: limit
                .map(|names| names.iter().map(|name| (*name).to_string()).collect()),
            ..SecurityPolicy::default()
        };
        let mut history = vec![ChatMessage::user("go".to_string())];
        run_tool_call_loop(ToolLoop {
            parent_agent_alias: None,
            served_route_sink: None,
            sop_reassembly: None,
            capability_binding: None,
            exec: ResolvedAgentExecution {
                model_access: ResolvedModelAccess {
                    model_provider: &provider,
                    provider_name: "primary",
                    model: "main-model",
                    dispatch_model: "main-model",
                    temperature: None,
                },
                tools_registry: &registry,
                observer: &NoopObserver,
                silent: true,
                approval: None,
                multimodal_config: &zeroclaw_config::schema::MultimodalConfig::default(),
                config: None,
                max_tool_iterations: 6,
                hooks: None,
                excluded_tools: &[],
                dedup_exempt_tools: &[],
                activated_tools: None,
                model_switch_callback: None,
                pacing: &zeroclaw_config::schema::PacingConfig::default(),
                strict_tool_parsing: false,
                parallel_tools: false,
                max_tool_result_chars: 0,
                keep_tool_context_turns: 2,
                context_limits: zeroclaw_config::schema::ResolvedContextLimits::legacy_fallback(0),
                context_limits_resolver: None,
                receipt_generator: None,
                knobs: &LoopKnobs::default(),
                security: Some(&security),
            },
            history: &mut history,
            history_has_trim_breadcrumb: &mut false,
            injected_memory_preamble: &mut None,
            channel_name: "cli",
            channel_reply_target: None,
            cancellation_token: None,
            on_delta: None,
            shared_budget: None,
            channel: None,
            collected_receipts: None,
            event_tx: None,
            steering: None,
            new_messages_out: None,
            image_cache: None,
            memory: None,
            ingress: IngressContext::sub_turn(),
            agent_alias: None,
            turn_id: "turn",
        })
        .await
        .expect("turn completes");
        counts.map(|count| count.load(Ordering::SeqCst))
    }

    const LIMIT: Option<&[&str]> = Some(&["alert", "ask_helper"]);

    #[tokio::test]
    async fn the_primary_model_may_submit() {
        assert_eq!(run(&[Call("submit"), Done], &[], LIMIT).await, [1, 0, 0]);
    }

    #[tokio::test]
    async fn a_fallback_model_may_alert_but_not_submit() {
        let ran = run(
            &[Fail, Fail, Fail],
            &[Call("submit"), Call("alert"), Done],
            LIMIT,
        )
        .await;
        assert_eq!(ran, [0, 1, 0]);
    }

    /// The primary answering again does not clear the turn: its history holds
    /// what the fallback wrote.
    #[tokio::test]
    async fn a_recovered_primary_still_may_not_submit_in_that_turn() {
        let ran = run(&[Fail, Call("submit"), Done], &[Call("alert")], LIMIT).await;
        assert_eq!(ran, [0, 1, 0]);
    }

    #[tokio::test]
    async fn a_fallback_inside_a_nested_agent_counts_for_the_caller() {
        let ran = run(&[Call("ask_helper"), Call("submit"), Done], &[], LIMIT).await;
        assert_eq!(ran, [0, 0, 1]);
    }

    #[tokio::test]
    async fn without_the_setting_nothing_changes() {
        let ran = run(&[Fail, Fail], &[Call("submit"), Done], None).await;
        assert_eq!(ran, [1, 0, 0]);
    }

    #[tokio::test]
    async fn background_delegation_is_refused_only_under_the_limit() {
        let background = json!({ "agent": "researcher", "background": true });
        let limited = Some(vec!["delegate".to_string()]);
        super::scope(limited, async {
            assert!(super::refusal("delegate", &background).is_some());
            assert!(super::refusal("delegate", &json!({})).is_none());
        })
        .await;
        super::scope(None, async {
            assert!(super::refusal("delegate", &background).is_none());
        })
        .await;
    }
}
