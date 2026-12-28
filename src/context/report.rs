//! Estimated contents of the next model request.

use crate::context::conversation::{Conversation, PromptComponents};
use crate::context::tokens::TokenCounter;
use crate::model::{ModelMessage, ModelRole};
use crate::tool::ToolSpec;
use serde::{Deserialize, Serialize};
use std::fmt;

const IMAGE_TOKENS: usize = 1_500;

pub fn tool_schema_tokens(specs: &[ToolSpec]) -> usize {
    let counter = TokenCounter;
    specs
        .iter()
        .map(|spec| {
            counter
                .count(&serde_json::to_string(spec).expect("tool specifications serialize to JSON"))
        })
        .sum()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TokenShare {
    pub tokens: usize,
    pub percent_of_cap: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolSchemaEstimate {
    pub name: String,
    pub tokens: usize,
    pub percent_of_cap: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstructionEstimate {
    pub path: String,
    pub tokens: usize,
    pub percent_of_cap: f64,
    pub omitted_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContextBreakdown {
    pub context_cap_tokens: usize,
    pub total_tokens: usize,
    pub total_percent_of_cap: f64,
    pub system_prompt: TokenShare,
    pub tool_schemas: TokenShare,
    pub tool_schemas_native: bool,
    pub tools: Vec<ToolSchemaEstimate>,
    pub project_instructions: Vec<InstructionEstimate>,
    pub memory_index: TokenShare,
    pub skills_index: TokenShare,
    pub conversation_history: TokenShare,
}

impl ContextBreakdown {
    pub(crate) fn new(
        conversation: &Conversation,
        specs: &[ToolSpec],
        request: &[ModelMessage],
        native_tools: bool,
        components: &PromptComponents,
    ) -> Self {
        let counter = TokenCounter;
        let cap = conversation.cap().max_tokens;
        let percent = |tokens: usize| {
            if cap == 0 {
                0.0
            } else {
                tokens as f64 * 100.0 / cap as f64
            }
        };
        let scaled =
            |tokens: usize| (tokens as f64 * conversation.calibration_ratio()).ceil() as usize;

        let system_prompt_raw = request
            .iter()
            .find(|message| message.role == ModelRole::System)
            .map(|message| counter.count_message("system", &message.content))
            .unwrap_or_default();
        let history_raw = request
            .iter()
            .filter(|message| message.role != ModelRole::System)
            .map(|message| {
                let mut tokens = counter.count_message(
                    &format!("{:?}", message.role).to_lowercase(),
                    &message.content,
                );
                if let Some(calls) = &message.tool_calls {
                    for call in calls {
                        tokens += counter.count(&call.name) + counter.count(&call.args.to_string());
                    }
                }
                tokens + message.extras.images.len() * IMAGE_TOKENS
            })
            .sum::<usize>();

        let tools = specs
            .iter()
            .map(|spec| {
                let serialized =
                    serde_json::to_string(spec).expect("tool specifications serialize to JSON");
                let tokens = counter.count(&serialized);
                ToolSchemaEstimate {
                    name: spec.name.clone(),
                    tokens,
                    percent_of_cap: percent(tokens),
                }
            })
            .collect::<Vec<_>>();
        let schema_tokens = tool_schema_tokens(specs);
        let system_prompt_tokens = scaled(system_prompt_raw);
        let history_tokens = scaled(history_raw);
        let total_raw =
            system_prompt_raw + history_raw + if native_tools { schema_tokens } else { 0 };
        let total_tokens = scaled(total_raw);

        let project_instructions = components
            .instructions
            .iter()
            .map(|file| {
                let mut text = format!(
                    "\n### {}\n\n{}",
                    file.path.display(),
                    file.content.trim_end()
                );
                if file.omitted_bytes > 0 {
                    text.push_str(&format!(
                        "\n[truncated: {} bytes omitted; `read` {} for the rest]",
                        file.omitted_bytes,
                        file.path.display()
                    ));
                }

                let tokens = counter.count(&text);
                InstructionEstimate {
                    path: file.path.display().to_string(),
                    tokens,
                    percent_of_cap: percent(tokens),
                    omitted_bytes: file.omitted_bytes,
                }
            })
            .collect();
        let memory_tokens = counter.count(&components.memory_index);
        let skills_tokens = counter.count(&components.skills_index);

        Self {
            context_cap_tokens: cap,
            total_tokens,
            total_percent_of_cap: percent(total_tokens),
            system_prompt: TokenShare {
                tokens: system_prompt_tokens,
                percent_of_cap: percent(system_prompt_tokens),
            },
            tool_schemas: TokenShare {
                tokens: schema_tokens,
                percent_of_cap: percent(schema_tokens),
            },
            tool_schemas_native: native_tools,
            tools,
            project_instructions,
            memory_index: TokenShare {
                tokens: memory_tokens,
                percent_of_cap: percent(memory_tokens),
            },
            skills_index: TokenShare {
                tokens: skills_tokens,
                percent_of_cap: percent(skills_tokens),
            },
            conversation_history: TokenShare {
                tokens: history_tokens,
                percent_of_cap: percent(history_tokens),
            },
        }
    }
}

impl fmt::Display for ContextBreakdown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let compact = |tokens: usize| -> String {
            if tokens >= 1_000_000 {
                format!("{:.1}M", tokens as f64 / 1_000_000.0)
            } else if tokens >= 1_000 {
                format!("{:.1}K", tokens as f64 / 1_000.0)
            } else {
                tokens.to_string()
            }
        };

        writeln!(
            f,
            "Context estimate: {}/{} ({:.1}%)",
            compact(self.total_tokens),
            compact(self.context_cap_tokens),
            self.total_percent_of_cap
        )?;
        writeln!(
            f,
            "  System prompt: {} ({:.1}%)",
            compact(self.system_prompt.tokens),
            self.system_prompt.percent_of_cap
        )?;
        if !self.project_instructions.is_empty() {
            let instr_tokens: usize = self.project_instructions.iter().map(|i| i.tokens).sum();
            let instr_percent: f64 = self
                .project_instructions
                .iter()
                .map(|i| i.percent_of_cap)
                .sum();
            writeln!(
                f,
                "  Project instructions ({} file{}): {} ({:.1}%)",
                self.project_instructions.len(),
                if self.project_instructions.len() == 1 {
                    ""
                } else {
                    "s"
                },
                compact(instr_tokens),
                instr_percent
            )?;
        }
        writeln!(
            f,
            "  Memory index: {} ({:.1}%)",
            compact(self.memory_index.tokens),
            self.memory_index.percent_of_cap
        )?;
        writeln!(
            f,
            "  Skills index: {} ({:.1}%)",
            compact(self.skills_index.tokens),
            self.skills_index.percent_of_cap
        )?;
        writeln!(
            f,
            "  Tool schemas{}: {} ({:.1}%)",
            if self.tool_schemas_native {
                ""
            } else {
                " (text)"
            },
            compact(self.tool_schemas.tokens),
            self.tool_schemas.percent_of_cap
        )?;
        if !self.tools.is_empty() {
            let tool_tokens: usize = self.tools.iter().map(|t| t.tokens).sum();
            let tool_percent: f64 = self.tools.iter().map(|t| t.percent_of_cap).sum();
            writeln!(
                f,
                "  Tools ({}): {} ({:.1}%)",
                self.tools.len(),
                compact(tool_tokens),
                tool_percent
            )?;
        }
        write!(
            f,
            "  Conversation history: {} ({:.1}%)",
            compact(self.conversation_history.tokens),
            self.conversation_history.percent_of_cap
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::memory::{InstructionFile, MemoryIndex};
    use crate::context::{ProjectContext, PromptComponents};
    use crate::model::{ModelCapabilities, ModelTier, system_prompt_template};
    use crate::tool::{TodoList, builtin::EditFormat, builtin_registry};

    #[test]
    fn reports_request_sections_and_cap_shares() {
        let spec = ToolSpec::new("read", "Read a file", serde_json::json!({"type":"object"}));
        let mut conversation = Conversation::with_system_prompt_components(
            "system prompt".to_string(),
            1000,
            ModelCapabilities::default(),
            PromptComponents {
                instructions: vec![crate::context::memory::InstructionFile {
                    path: "AGENTS.md".into(),
                    content: "Be concise".into(),
                    omitted_bytes: 8,
                }],
                memory_index: "memory notes".into(),
                skills_index: "skills index".into(),
            },
        );
        conversation.add_user_message("Do a task".into()).unwrap();
        let request = vec![
            ModelMessage {
                role: ModelRole::System,
                content: "system prompt".into(),
                ..Default::default()
            },
            ModelMessage {
                role: ModelRole::User,
                content: "Do a task".into(),
                ..Default::default()
            },
        ];
        let specs = vec![spec];
        let report = conversation.estimate_request(&specs, &request, true);

        assert_eq!(
            report.system_prompt.tokens,
            TokenCounter.count_message("system", "system prompt")
        );
        assert_eq!(report.tools.len(), 1);
        assert!(report.tools[0].tokens > 0);
        assert_eq!(report.project_instructions[0].omitted_bytes, 8);
        assert_eq!(
            report.memory_index.tokens,
            TokenCounter.count("memory notes")
        );
        assert_eq!(report.tool_schemas.tokens, tool_schema_tokens(&specs));
        assert_eq!(
            report.skills_index.tokens,
            TokenCounter.count("skills index")
        );
        assert!((report.total_percent_of_cap - report.total_tokens as f64 / 10.0).abs() < 0.001);

        let text_request = vec![
            ModelMessage {
                role: ModelRole::System,
                content: "system prompt with text-tool descriptions".into(),
                ..Default::default()
            },
            request[1].clone(),
        ];
        let text_report = conversation.estimate_request(&specs, &text_request, false);
        assert_eq!(
            text_report.total_tokens,
            TokenCounter.count_message("system", &text_request[0].content)
                + TokenCounter.count_message("user", "Do a task")
        );
        assert!(!text_report.tool_schemas_native);
    }

    #[test]
    fn prompt_details_match_the_prompt_builder() {
        let dir = tempfile::tempdir().unwrap();
        let skills_dir = dir.path().join("skills");
        std::fs::create_dir_all(&skills_dir).unwrap();
        std::fs::write(
            skills_dir.join("deploy.md"),
            "---\nname: deploy\ndescription: Deploy safely\n---\nRelease steps",
        )
        .unwrap();
        let project = ProjectContext {
            instructions: vec![InstructionFile {
                path: dir.path().join("AGENTS.md"),
                content: "Use the project conventions.".into(),
                omitted_bytes: 12,
            }],
            memory: Some(vec![MemoryIndex {
                label: "Project",
                dir: dir.path().join(".okeanos").join("memory"),
                content: "Rust workspace layout".into(),
                truncated: false,
            }]),
            project_root: Some(dir.path().to_path_buf()),
        };
        let (prompt, components) = crate::context::build_system_prompt_with_context_components(
            ModelTier::Mid,
            Some(&skills_dir),
            &project,
        )
        .unwrap();

        assert_eq!(
            prompt,
            crate::context::build_system_prompt_with_context(
                ModelTier::Mid,
                Some(&skills_dir),
                &project,
            )
            .unwrap()
        );
        assert!(prompt.contains("Use the project conventions."));
        assert!(prompt.contains("Rust workspace layout"));
        assert!(prompt.contains("Release steps"));
        assert!(prompt.ends_with(&components.skills_index));
        assert!(components.skills_index.contains("- deploy: Deploy safely"));
        assert_eq!(components.memory_index, project.render_memory());
    }

    #[test]
    fn records_builtin_prompt_and_schema_baselines() {
        let budgets = [
            // Tiny window: minimal set, including `write` (85 tokens) for creating files.
            (ModelTier::Small, 8_192, 960),
            // Weak model with a roomy window: every tool, simplified `edit`.
            (ModelTier::Small, 1_000_000, 1_754),
            (ModelTier::Mid, 128_000, 1_754),
            (ModelTier::Frontier, 200_000, 1_754),
        ];
        for (tier, max_context, schema_ceiling) in budgets {
            let prompt_tokens = TokenCounter.count_message("system", system_prompt_template(tier));
            let registry = builtin_registry(
                tier,
                max_context,
                EditFormat::default_for_tier(tier),
                &TodoList::new(),
            );
            let specs = registry.specs();
            let schema_tokens = tool_schema_tokens(&specs);
            let per_tool = specs
                .iter()
                .map(|spec| {
                    format!(
                        "{}={}",
                        spec.name,
                        TokenCounter.count(
                            &serde_json::to_string(spec)
                                .expect("tool specifications serialize to JSON")
                        )
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            println!("{tier}: prompt={prompt_tokens}, schemas={schema_tokens}; {per_tool}");
            assert!(
                prompt_tokens < 1_000,
                "{tier} prompt is {prompt_tokens} tokens"
            );
            assert!(
                schema_tokens <= schema_ceiling,
                "{tier} schemas use {schema_tokens} tokens; ceiling is {schema_ceiling}"
            );
        }
    }
}
