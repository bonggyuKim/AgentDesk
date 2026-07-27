use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::services::tmux_common::RotatingJsonlWriter;
use crate::services::tmux_wrapper::render_for_terminal;

const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const FIRST_EVENT_TIMEOUT: Duration = Duration::from_secs(120);
const TURN_IDLE_TIMEOUT: Duration = Duration::from_secs(3600);
const TURN_HARD_CEILING: Duration = Duration::from_secs(4 * 3600);

pub(crate) struct AppServerLaunchOptions<'a> {
    pub codex_bin: &'a str,
    pub model: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
    pub developer_instructions: Option<&'a str>,
    pub resume_thread_id: Option<&'a str>,
    pub fast_mode_enabled: Option<bool>,
    pub goals_enabled: Option<bool>,
    pub compact_token_limit: Option<u64>,
    pub working_dir: &'a str,
    pub add_dirs: &'a [String],
}

#[derive(Debug)]
pub(crate) struct AppServerTurnError {
    message: String,
    turn_accepted: bool,
}

impl AppServerTurnError {
    pub(crate) fn can_fallback_without_replay_risk(&self) -> bool {
        !self.turn_accepted
    }

    pub(crate) fn message(&self) -> &str {
        &self.message
    }
}

pub(crate) struct PersistentCodexAppServer {
    child: Child,
    child_stdin: ChildStdin,
    stdout_rx: mpsc::Receiver<Result<Option<Value>, String>>,
    stderr: Arc<Mutex<String>>,
    next_request_id: u64,
    thread_id: String,
    reasoning_effort: Option<String>,
    working_dir: String,
    service_tier: Option<String>,
}

impl PersistentCodexAppServer {
    pub(crate) fn start(options: AppServerLaunchOptions<'_>) -> Result<Self, String> {
        let mut args = Vec::new();
        append_config_override(
            &mut args,
            "model_reasoning_effort",
            options.reasoning_effort,
        );
        if let Some(limit) = options.compact_token_limit.filter(|limit| *limit > 0) {
            args.extend([
                "-c".to_string(),
                format!("model_auto_compact_token_limit={limit}"),
            ]);
        }
        append_feature_override(&mut args, "fast_mode", options.fast_mode_enabled);
        append_feature_override(&mut args, "goals", options.goals_enabled);
        args.extend([
            "app-server".to_string(),
            "--listen".to_string(),
            "stdio://".to_string(),
        ]);

        let mut command = Command::new(options.codex_bin);
        crate::services::platform::augment_exec_path(&mut command, options.codex_bin);
        crate::services::process::configure_child_process_group(&mut command);
        let (child_rust_log, child_rust_log_source) = codex_app_server_child_rust_log();
        tracing::info!(
            target: "codex_app_server",
            "[codex app-server] child RUST_LOG={child_rust_log} source={child_rust_log_source}"
        );
        let mut child = command
            .args(&args)
            .current_dir(options.working_dir)
            .env("RUST_LOG", &child_rust_log)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("Failed to start Codex app-server: {error}"))?;

        let child_stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to capture Codex app-server stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to capture Codex app-server stdout".to_string())?;
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(child_stderr) = child.stderr.take() {
            drain_stderr(child_stderr, stderr.clone());
        }
        let stdout_rx = read_json_lines(stdout);

        let mut server = Self {
            child,
            child_stdin,
            stdout_rx,
            stderr,
            next_request_id: 1,
            thread_id: String::new(),
            reasoning_effort: options.reasoning_effort.map(str::to_string),
            working_dir: options.working_dir.to_string(),
            service_tier: options
                .fast_mode_enabled
                .filter(|enabled| *enabled)
                .map(|_| "fast".to_string()),
        };

        server.initialize()?;
        let thread_id = server.start_or_resume_thread(&options)?;
        server.thread_id = thread_id;
        Ok(server)
    }

    pub(crate) fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub(crate) fn run_turn(
        &mut self,
        output: &mut RotatingJsonlWriter,
        prompt: &str,
    ) -> Result<(), AppServerTurnError> {
        let started_at = Instant::now();
        let request_id = self.next_id();
        let mut params = json!({
            "threadId": self.thread_id,
            "input": [{ "type": "text", "text": prompt }],
            "cwd": self.working_dir,
            "approvalPolicy": "never",
            "sandboxPolicy": { "type": "dangerFullAccess" },
        });
        if let Some(effort) = &self.reasoning_effort {
            params["effort"] = Value::String(effort.clone());
        }
        if let Some(service_tier) = &self.service_tier {
            params["serviceTier"] = Value::String(service_tier.clone());
        }
        self.send(json!({
            "method": "turn/start",
            "id": request_id,
            "params": params,
        }))
        .map_err(|message| AppServerTurnError {
            message,
            turn_accepted: false,
        })?;

        let mut accepted = false;
        let mut turn_id: Option<String> = None;
        let mut state = AppServerTurnState::default();
        let mut buffered_notifications = Vec::new();

        loop {
            if started_at.elapsed() >= TURN_HARD_CEILING {
                return Err(AppServerTurnError {
                    message: format!(
                        "Codex app-server turn exceeded hard ceiling of {}s",
                        TURN_HARD_CEILING.as_secs()
                    ),
                    turn_accepted: accepted,
                });
            }
            let timeout = if accepted {
                TURN_IDLE_TIMEOUT.min(TURN_HARD_CEILING.saturating_sub(started_at.elapsed()))
            } else {
                FIRST_EVENT_TIMEOUT.saturating_sub(started_at.elapsed())
            };
            if timeout.is_zero() {
                return Err(AppServerTurnError {
                    message: format!(
                        "Codex app-server did not accept the turn within {}s",
                        FIRST_EVENT_TIMEOUT.as_secs()
                    ),
                    turn_accepted: false,
                });
            }
            let message = self.recv(timeout).map_err(|message| AppServerTurnError {
                message,
                turn_accepted: accepted,
            })?;

            if message.get("id").and_then(Value::as_u64) == Some(request_id) {
                if let Some(error) = message.get("error") {
                    return Err(AppServerTurnError {
                        message: format_rpc_error("turn/start", error),
                        turn_accepted: false,
                    });
                }
                turn_id = message
                    .pointer("/result/turn/id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if turn_id.is_none() {
                    return Err(AppServerTurnError {
                        message: "Codex app-server turn/start response omitted turn.id".to_string(),
                        turn_accepted: false,
                    });
                }
                accepted = true;
                for notification in buffered_notifications.drain(..) {
                    if handle_notification(
                        output,
                        &notification,
                        &self.thread_id,
                        turn_id.as_deref(),
                        &mut state,
                        started_at,
                    )? {
                        return Ok(());
                    }
                }
                continue;
            }

            if message.get("method").is_some() {
                if !accepted {
                    if message.get("method").and_then(Value::as_str) == Some("turn/started")
                        && message.pointer("/params/threadId").and_then(Value::as_str)
                            == Some(self.thread_id.as_str())
                    {
                        turn_id = message
                            .pointer("/params/turn/id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        accepted = true;
                    }
                    buffered_notifications.push(message);
                    if !accepted {
                        continue;
                    }
                    for notification in buffered_notifications.drain(..) {
                        if handle_notification(
                            output,
                            &notification,
                            &self.thread_id,
                            turn_id.as_deref(),
                            &mut state,
                            started_at,
                        )? {
                            return Ok(());
                        }
                    }
                    continue;
                }
                if handle_notification(
                    output,
                    &message,
                    &self.thread_id,
                    turn_id.as_deref(),
                    &mut state,
                    started_at,
                )? {
                    return Ok(());
                }
            }
        }
    }

    fn initialize(&mut self) -> Result<(), String> {
        let request_id = self.next_id();
        self.send(json!({
            "method": "initialize",
            "id": request_id,
            "params": {
                "clientInfo": {
                    "name": "agentdesk",
                    "title": "AgentDesk",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": {
                    "optOutNotificationMethods": [
                        "item/agentMessage/delta",
                        "item/reasoning/textDelta",
                        "item/reasoning/summaryTextDelta",
                        "item/commandExecution/outputDelta"
                    ]
                }
            }
        }))?;
        self.wait_for_response(request_id, "initialize")?;
        self.send(json!({ "method": "initialized", "params": {} }))
    }

    fn start_or_resume_thread(
        &mut self,
        options: &AppServerLaunchOptions<'_>,
    ) -> Result<String, String> {
        let mut common = json!({
            "cwd": options.working_dir,
            "approvalPolicy": "never",
            "sandbox": "danger-full-access",
        });
        if let Some(model) = options.model {
            common["model"] = Value::String(model.to_string());
        }
        if let Some(instructions) = options.developer_instructions {
            common["developerInstructions"] = Value::String(instructions.to_string());
        }
        if !options.add_dirs.is_empty() {
            common["runtimeWorkspaceRoots"] = json!(options.add_dirs);
        }
        if let Some(service_tier) = &self.service_tier {
            common["serviceTier"] = Value::String(service_tier.clone());
        }

        if let Some(existing) = options
            .resume_thread_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let mut resume = common.clone();
            resume["threadId"] = Value::String(existing.to_string());
            let request_id = self.next_id();
            self.send(json!({ "method": "thread/resume", "id": request_id, "params": resume }))?;
            if let Ok(response) = self.wait_for_response(request_id, "thread/resume") {
                if let Some(id) = response
                    .pointer("/result/thread/id")
                    .and_then(Value::as_str)
                {
                    return Ok(id.to_string());
                }
            }
            eprintln!(
                "\x1b[90m[codex app-server could not resume {existing}; starting a new thread]\x1b[0m"
            );
        }

        let request_id = self.next_id();
        self.send(json!({ "method": "thread/start", "id": request_id, "params": common }))?;
        let response = self.wait_for_response(request_id, "thread/start")?;
        response
            .pointer("/result/thread/id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "Codex app-server thread/start response omitted thread.id".to_string())
    }

    fn wait_for_response(&mut self, request_id: u64, method: &str) -> Result<Value, String> {
        let deadline = Instant::now() + INITIALIZE_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!("Codex app-server {method} timed out"));
            }
            let message = self.recv(remaining)?;
            if message.get("id").and_then(Value::as_u64) != Some(request_id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(format_rpc_error(method, error));
            }
            return Ok(message);
        }
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.saturating_add(1);
        id
    }

    fn send(&mut self, message: Value) -> Result<(), String> {
        let line = serde_json::to_string(&message)
            .map_err(|error| format!("serialize Codex app-server request: {error}"))?;
        writeln!(self.child_stdin, "{line}")
            .map_err(|error| format!("write Codex app-server request: {error}"))?;
        self.child_stdin
            .flush()
            .map_err(|error| format!("flush Codex app-server request: {error}"))
    }

    fn recv(&mut self, timeout: Duration) -> Result<Value, String> {
        match self.stdout_rx.recv_timeout(timeout) {
            Ok(Ok(Some(value))) => Ok(value),
            Ok(Ok(None)) => Err(self.exit_message("stdout closed")),
            Ok(Err(error)) => Err(error),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "Codex app-server produced no protocol message for {}s",
                timeout.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(self.exit_message("stdout reader disconnected"))
            }
        }
    }

    fn exit_message(&mut self, reason: &str) -> String {
        let status = self
            .child
            .try_wait()
            .ok()
            .flatten()
            .map(|status| format!(" with status {status}"))
            .unwrap_or_default();
        let stderr = self
            .stderr
            .lock()
            .map(|value| value.trim().to_string())
            .unwrap_or_default();
        if stderr.is_empty() {
            format!("Codex app-server {reason}{status}")
        } else {
            format!("Codex app-server {reason}{status}: {stderr}")
        }
    }
}

impl Drop for PersistentCodexAppServer {
    fn drop(&mut self) {
        crate::services::process::kill_pid_tree(self.child.id());
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct AppServerTurnState {
    final_text: String,
    completed_items: HashSet<String>,
    last_usage: Option<AppServerTokenUsage>,
    last_error: Option<String>,
}

#[derive(Clone, Copy)]
struct AppServerTokenUsage {
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
}

fn handle_notification(
    output: &mut RotatingJsonlWriter,
    message: &Value,
    thread_id: &str,
    turn_id: Option<&str>,
    state: &mut AppServerTurnState,
    started_at: Instant,
) -> Result<bool, AppServerTurnError> {
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").unwrap_or(&Value::Null);
    if params
        .get("threadId")
        .and_then(Value::as_str)
        .is_some_and(|id| id != thread_id)
    {
        return Ok(false);
    }
    if let (Some(expected), Some(actual)) = (turn_id, params.get("turnId").and_then(Value::as_str))
    {
        if expected != actual {
            return Ok(false);
        }
    }

    match method {
        "item/started" => {
            if let Some(item) = params.get("item") {
                emit_item_started(output, item).map_err(accepted_error)?;
            }
        }
        "item/completed" => {
            if let Some(item) = params.get("item") {
                emit_item_completed(output, item, state).map_err(accepted_error)?;
            }
        }
        "thread/tokenUsage/updated" => capture_usage(params, state),
        "error" => {
            if !params
                .get("willRetry")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let message = params
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("Unknown Codex app-server error");
                state.last_error = Some(message.to_string());
            }
        }
        "turn/completed" => {
            let turn = params.get("turn").unwrap_or(&Value::Null);
            if turn_id
                .is_some_and(|expected| turn.get("id").and_then(Value::as_str) != Some(expected))
            {
                return Ok(false);
            }
            if let Some(items) = turn.get("items").and_then(Value::as_array) {
                for item in items {
                    emit_item_completed(output, item, state).map_err(accepted_error)?;
                }
            }
            let status = turn
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("failed");
            if status == "completed" {
                emit_success(output, thread_id, state, started_at).map_err(accepted_error)?;
            } else {
                let message = turn
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .or(state.last_error.as_deref())
                    .unwrap_or("Codex app-server turn did not complete successfully");
                emit_result_error(output, message);
            }
            return Ok(true);
        }
        _ => {}
    }
    Ok(false)
}

fn emit_item_started(output: &mut RotatingJsonlWriter, item: &Value) -> Result<(), String> {
    if item.get("type").and_then(Value::as_str) != Some("commandExecution") {
        return Ok(());
    }
    let command = item.get("command").and_then(Value::as_str).unwrap_or("");
    if command.is_empty() {
        return Ok(());
    }
    emit_json_line(
        output,
        json!({
            "type": "assistant",
            "message": { "content": [{
                "type": "tool_use",
                "name": "Bash",
                "input": { "command": command }
            }]}
        }),
    )
}

fn emit_item_completed(
    output: &mut RotatingJsonlWriter,
    item: &Value,
    state: &mut AppServerTurnState,
) -> Result<(), String> {
    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
    if !item_id.is_empty() && !state.completed_items.insert(item_id.to_string()) {
        return Ok(());
    }
    match item.get("type").and_then(Value::as_str).unwrap_or("") {
        "agentMessage" => {
            let text = item.get("text").and_then(Value::as_str).unwrap_or("");
            if text.is_empty() {
                return Ok(());
            }
            if item.get("phase").and_then(Value::as_str) != Some("commentary") {
                if !state.final_text.is_empty() {
                    state.final_text.push_str("\n\n");
                }
                state.final_text.push_str(text);
            }
            emit_json_line(
                output,
                json!({
                    "type": "assistant",
                    "message": { "content": [{ "type": "text", "text": text }] }
                }),
            )?;
        }
        "commandExecution" => {
            let content = item
                .get("aggregatedOutput")
                .and_then(Value::as_str)
                .unwrap_or("");
            let is_error = item
                .get("exitCode")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0);
            emit_json_line(
                output,
                json!({
                    "type": "user",
                    "message": { "content": [{
                        "type": "tool_result",
                        "content": content,
                        "is_error": is_error
                    }]}
                }),
            )?;
        }
        "reasoning" => emit_json_line(
            output,
            json!({
                "type": "assistant",
                "message": { "content": [{ "type": "thinking" }] }
            }),
        )?,
        _ => {}
    }
    Ok(())
}

fn capture_usage(params: &Value, state: &mut AppServerTurnState) {
    let Some(last) = params.pointer("/tokenUsage/last") else {
        return;
    };
    state.last_usage = Some(AppServerTokenUsage {
        input_tokens: nonnegative_u64(last.get("inputTokens")),
        cached_input_tokens: nonnegative_u64(last.get("cachedInputTokens")),
        output_tokens: nonnegative_u64(last.get("outputTokens")),
    });
}

fn emit_success(
    output: &mut RotatingJsonlWriter,
    thread_id: &str,
    state: &AppServerTurnState,
    started_at: Instant,
) -> Result<(), String> {
    let mut value = json!({
        "type": "result",
        "subtype": "success",
        "result": state.final_text,
        "session_id": thread_id,
        "duration_ms": started_at.elapsed().as_millis() as u64,
    });
    if let Some(usage) = state.last_usage.filter(|usage| usage.input_tokens > 0) {
        value["input_tokens"] = json!(usage.input_tokens);
        value["output_tokens"] = json!(usage.output_tokens);
        value["usage"] = json!({
            "input_tokens": usage.input_tokens.saturating_sub(usage.cached_input_tokens),
            "cache_read_input_tokens": usage.cached_input_tokens,
            "output_tokens": usage.output_tokens,
        });
    }
    emit_json_line(output, value)
}

fn emit_result_error(output: &mut RotatingJsonlWriter, message: &str) {
    let _ = emit_json_line(
        output,
        json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "errors": [message],
        }),
    );
}

fn emit_json_line(output: &mut RotatingJsonlWriter, value: Value) -> Result<(), String> {
    let line = serde_json::to_string(&value)
        .map_err(|error| format!("serialize app-server output line: {error}"))?;
    output
        .write_line(&line)
        .map_err(|error| format!("write app-server output line: {error}"))?;
    render_for_terminal(&line);
    Ok(())
}

fn accepted_error(message: String) -> AppServerTurnError {
    AppServerTurnError {
        message,
        turn_accepted: true,
    }
}

fn append_config_override(args: &mut Vec<String>, key: &str, value: Option<&str>) {
    if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
        args.extend(["-c".to_string(), format!("{key}={value:?}")]);
    }
}

fn append_feature_override(args: &mut Vec<String>, feature: &str, enabled: Option<bool>) {
    if let Some(enabled) = enabled {
        args.extend(["-c".to_string(), format!("features.{feature}={enabled}")]);
    }
}

fn read_json_lines(
    stdout: impl std::io::Read + Send + 'static,
) -> mpsc::Receiver<Result<Option<Value>, String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let line = match line {
                Ok(line) => line,
                Err(error) => {
                    let _ = tx.send(Err(format!("read Codex app-server stdout: {error}")));
                    return;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str(&line) {
                Ok(value) => {
                    if tx.send(Ok(Some(value))).is_err() {
                        return;
                    }
                }
                Err(error) => {
                    let _ = tx.send(Err(format!(
                        "parse Codex app-server protocol line: {error}: {line}"
                    )));
                    return;
                }
            }
        }
        let _ = tx.send(Ok(None));
    });
    rx
}

/// `RUST_LOG` handed to the Codex app-server child.
///
/// Codex is itself a `tracing` binary, so without an explicit value it inherits
/// AgentDesk's own `RUST_LOG` — and the dcserver launcher exports
/// `RUST_LOG=info`, at which level Codex emits an event for every span `enter`
/// and `exit`. `drain_stderr` then relays each one to our stderr, which the
/// launcher appends to `dcserver.console.log` with no size bound (unlike the
/// tracing sink in `dcserver.stdout.log`, which rotates). Measured over a 12MB
/// window of that file: 22351 of 22388 lines were app-server relay lines, and
/// 21800 of those were bare span transitions — 1.05GB of noise in four days.
///
/// `warn` is the default because the relayed stderr is only ever *read* when a
/// launch or turn fails, and that diagnostic value lives in warnings and
/// errors, not span transitions. Set `AGENTDESK_CODEX_APP_SERVER_RUST_LOG` to
/// restore verbose child logging while debugging.
/// Returns the level plus where it came from, so the launch path can log which
/// branch QA is actually observing.
fn codex_app_server_child_rust_log() -> (String, &'static str) {
    match std::env::var("AGENTDESK_CODEX_APP_SERVER_RUST_LOG")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        Some(value) => (value, "env:AGENTDESK_CODEX_APP_SERVER_RUST_LOG"),
        None => ("warn".to_string(), "default"),
    }
}

fn drain_stderr(stderr: impl std::io::Read + Send + 'static, target: Arc<Mutex<String>>) {
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("\x1b[90m[codex app-server] {line}\x1b[0m");
            if let Ok(mut buffer) = target.lock() {
                if buffer.len() > 64 * 1024 {
                    buffer.clear();
                }
                buffer.push_str(&line);
                buffer.push('\n');
            }
        }
    });
}

fn format_rpc_error(method: &str, error: &Value) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("unknown JSON-RPC error");
    format!("Codex app-server {method} failed: {message}")
}

fn nonnegative_u64(value: Option<&Value>) -> u64 {
    value
        .and_then(Value::as_i64)
        .and_then(|value| u64::try_from(value).ok())
        .or_else(|| value.and_then(Value::as_u64))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_rust_log_defaults_to_warn_and_honours_override() {
        // Serialized against itself: env mutation is process-wide.
        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap();
        const KEY: &str = "AGENTDESK_CODEX_APP_SERVER_RUST_LOG";
        let saved = std::env::var_os(KEY);

        // SAFETY: ENV_LOCK serializes this process-wide mutation and the
        // previous value is restored before the guard is released.
        unsafe {
            std::env::remove_var(KEY);
        }
        // Unset must NOT fall through to AgentDesk's own RUST_LOG=info: that
        // inheritance is what flooded dcserver.console.log with span events.
        assert_eq!(
            codex_app_server_child_rust_log(),
            ("warn".to_string(), "default")
        );

        // SAFETY: as above.
        unsafe {
            std::env::set_var(KEY, "  debug  ");
        }
        assert_eq!(
            codex_app_server_child_rust_log(),
            (
                "debug".to_string(),
                "env:AGENTDESK_CODEX_APP_SERVER_RUST_LOG"
            ),
            "override should be trimmed and reported as env-sourced"
        );

        // Whitespace-only is treated as unset rather than as an empty filter,
        // which tracing would read as "log nothing".
        // SAFETY: as above.
        unsafe {
            std::env::set_var(KEY, "   ");
        }
        assert_eq!(
            codex_app_server_child_rust_log(),
            ("warn".to_string(), "default")
        );

        // SAFETY: as above.
        unsafe {
            match saved {
                Some(value) => std::env::set_var(KEY, value),
                None => std::env::remove_var(KEY),
            }
        }
    }

    #[test]
    fn fallback_is_only_safe_before_turn_acceptance() {
        assert!(
            AppServerTurnError {
                message: "rejected".to_string(),
                turn_accepted: false,
            }
            .can_fallback_without_replay_risk()
        );
        assert!(
            !AppServerTurnError {
                message: "stream closed".to_string(),
                turn_accepted: true,
            }
            .can_fallback_without_replay_risk()
        );
    }

    #[test]
    fn token_usage_uses_last_turn_not_total() {
        let mut state = AppServerTurnState::default();
        capture_usage(
            &json!({
                "tokenUsage": {
                    "last": { "inputTokens": 50, "cachedInputTokens": 30, "outputTokens": 7 },
                    "total": { "inputTokens": 5000, "cachedInputTokens": 3000, "outputTokens": 700 }
                }
            }),
            &mut state,
        );
        let usage = state.last_usage.unwrap();
        assert_eq!(usage.input_tokens, 50);
        assert_eq!(usage.cached_input_tokens, 30);
        assert_eq!(usage.output_tokens, 7);
    }
}
