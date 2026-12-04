use super::*;
use crate::tool::builtin::RunTool;
use crate::tool::tool_trait::Tool as _;

const FEEDBACK_OUTPUT_BYTES: usize = 1_200;
const DEFAULT_TIMEOUT_SECS: u64 = 120;

fn tail(text: &str) -> (String, bool) {
    if text.len() <= FEEDBACK_OUTPUT_BYTES {
        return (text.to_string(), false);
    }
    let start = text
        .char_indices()
        .find(|(index, _)| *index >= text.len() - FEEDBACK_OUTPUT_BYTES)
        .map_or(text.len(), |(index, _)| index);
    (
        format!(
            "[... output truncated; showing final {} bytes ...]\n{}",
            text.len() - start,
            &text[start..]
        ),
        true,
    )
}

impl<M: Model + 'static> ReactLoop<M> {
    pub(super) async fn check_stop_feedback(
        &mut self,
        shutdown_rx: &mut mpsc::Receiver<()>,
    ) -> Result<Vec<String>, ReactError> {
        if self.checks.is_empty() || self.recovery.changed_files.is_empty() {
            return Ok(Vec::new());
        }

        let changed_files = self.recovery.changed_files.clone();
        let project_root = self.project_dir();
        let checks = self.checks.clone();
        let mut feedback = Vec::new();

        for (index, check) in checks.iter().enumerate() {
            let patterns = check
                .files
                .iter()
                .map(|pattern| crate::harness::checks::glob_regex(pattern))
                .collect::<Result<Vec<_>, _>>()
                .map_err(ReactError::Tool)?;

            if !patterns.is_empty()
                && !changed_files.iter().any(|path| {
                    let relative = path.strip_prefix(&project_root).unwrap_or(path);
                    let relative = relative.to_string_lossy().replace('\\', "/");
                    patterns.iter().any(|pattern| pattern.is_match(&relative))
                })
            {
                continue;
            }

            let (program, args) = if cfg!(windows) {
                ("cmd", vec!["/C".to_string(), check.command.clone()])
            } else {
                ("sh", vec!["-c".to_string(), check.command.clone()])
            };
            let timeout_secs = check.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
            let mut call = ToolCall {
                id: format!("m49-check-{}-{index}", self.iteration),
                name: "run".into(),
                args: serde_json::json!({
                    "command": program,
                    "args": args,
                    "timeout_secs": timeout_secs,
                }),
                status: ToolCallStatus::Pending,
            };
            let run_tool = match &self.workspace_scope {
                Some(scope) => RunTool::new().with_workspace_scope(scope.clone()),
                None => RunTool::new().with_working_dir(project_root.clone()),
            };
            let spec = run_tool.spec();
            crate::tool::schema_check::check_args(&spec, &mut call.args)
                .map_err(ReactError::Tool)?;

            if let Err(error) = self.authorize(&mut call, &spec).await {
                match error {
                    ReactError::Tool(reason) => {
                        feedback.push(format!(
                            "[check: {}] could not run `{}`: {reason}",
                            check.name, check.command
                        ));
                        continue;
                    }
                    other => return Err(other),
                }
            }

            self.check_expensive_call_confirmation(&call).await?;
            self.check_cost_budget(&call).await?;
            self.take_snapshot(&format!("Before check {}", check.name))
                .await?;

            let result = tokio::select! {
                biased;
                _ = shutdown_rx.recv() => return Err(ReactError::Interrupted),
                result = run_tool.execute(call.args.clone()) => result,
            };
            let result = match result {
                Ok(result) => result,
                Err(error) => {
                    feedback.push(format!(
                        "[check: {}] could not run `{}`: {error}",
                        check.name, check.command
                    ));
                    continue;
                }
            };
            if let Some(hook_feedback) = self
                .hooks
                .post_tool_use("run", &call.args, &result.output)
                .await
            {
                feedback.push(format!(
                    "[check: {}] PostToolUse hook failed: {hook_feedback}",
                    check.name
                ));
            }

            if result.exit_code == Some(0) && !result.timed_out && !result.cancelled {
                continue;
            }

            let (output, clipped) = tail(&result.output);
            let status = if result.timed_out {
                format!("timed out after {timeout_secs}s")
            } else if result.cancelled {
                "was cancelled".to_string()
            } else {
                format!("exited with code {}", result.exit_code.unwrap_or(-1))
            };
            let truncated = if clipped || result.truncated {
                "\n[truncated output]"
            } else {
                ""
            };
            feedback.push(format!(
                "[check: {}] `{}` {status} (exit code: {}). Fix this before finishing:\n{}{}",
                check.name,
                check.command,
                result
                    .exit_code
                    .map_or_else(|| "unavailable".to_string(), |code| code.to_string()),
                output,
                truncated
            ));
        }

        Ok(feedback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_output_is_tail_bounded_and_marked() {
        let text = format!("{}END", "x".repeat(FEEDBACK_OUTPUT_BYTES));
        let (output, truncated) = tail(&text);
        assert!(truncated);
        assert!(output.contains("output truncated"));
        assert!(output.ends_with("END"));
        assert!(output.len() < FEEDBACK_OUTPUT_BYTES + 100);
    }

    #[test]
    fn short_failure_output_is_unchanged() {
        assert_eq!(tail("short"), ("short".into(), false));
    }
}
