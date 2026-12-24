use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    response::Response,
};
use futures_util::{sink::SinkExt, stream::StreamExt};
use kube::{
    api::{ApiResource, DynamicObject, GroupVersionKind, ListParams},
    Api, runtime::watcher,
};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use portable_pty::{CommandBuilder, MasterPty, NativePtySystem, PtySize, PtySystem};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::io::{Read, Write};
use std::process::Stdio;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    task::JoinHandle,
};
use tracing::{error, info, warn};

use kube::api::{AttachParams, AttachedProcess, TerminalSize};

use crate::handlers::crd::list_custom_resources_for_crd;
use crate::handlers::helm::HelmReleaseAggregator;
use crate::{models::CustomResourceItem, AppState};

fn custom_resource_from_dynamic(obj: DynamicObject) -> CustomResourceItem {
    let manifest = serde_json::to_value(&obj).unwrap_or_default();
    let labels = obj
        .metadata
        .labels
        .as_ref()
        .map(|bt| bt.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<HashMap<_, _>>());
    let annotations = obj
        .metadata
        .annotations
        .as_ref()
        .map(|bt| bt.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<HashMap<_, _>>());

    CustomResourceItem {
        name: obj.metadata.name.unwrap_or_default(),
        namespace: obj.metadata.namespace,
        created_at: obj.metadata.creation_timestamp.map(|t| t.0.to_rfc3339()),
        spec: obj.data.get("spec").cloned().unwrap_or(serde_json::Value::Null),
        status: obj.data.get("status").cloned(),
        labels,
        annotations,
        manifest,
    }
}

fn is_forbidden_or_missing_api(err: &kube::Error) -> bool {
    matches!(err, kube::Error::Api(api_err) if api_err.code == 403 || api_err.code == 404)
}

fn is_forbidden_or_missing_watch_api(err: &watcher::Error) -> bool {
    match err {
        watcher::Error::WatchError(api_err) => api_err.code == 403 || api_err.code == 404,
        watcher::Error::WatchFailed(client_err)
        | watcher::Error::InitialListFailed(client_err)
        | watcher::Error::WatchStartFailed(client_err) => is_forbidden_or_missing_api(client_err),
        _ => false,
    }
}

fn watch_retry_delay(error_text: &str, attempt: u32) -> u64 {
    let lower = error_text.to_lowercase();
    if lower.contains("429") || lower.contains("too many requests") {
        let retry_after = lower.split("retry-after").nth(1).and_then(|rest| {
            rest.chars()
                .skip_while(|ch| !ch.is_ascii_digit())
                .take_while(|ch| ch.is_ascii_digit())
                .collect::<String>()
                .parse::<u64>()
                .ok()
        });
        return retry_after.unwrap_or_else(|| u64::from((5 * attempt.max(1)).min(60))).clamp(1, 60);
    }
    u64::from(attempt.min(10).max(1))
}

async fn placeholder_error_message(state: &AppState) -> Option<String> {
    if state.is_auth_placeholder() {
        Some(
            state.auth_user_message().await.unwrap_or_else(|| {
                "Kubernetes cluster configuration is not available. Add kubeconfig and restart the app."
                    .to_string()
            }),
        )
    } else {
        None
    }
}

/// Pick an interactive login shell. Prefer `script` so the shell gets a real PTY
/// even when the runtime exec path did not pass `-t` (avoids bash ioctl / no
/// job-control warnings on HTTP/3 kubectl and non-TTY kube-rs sessions).
const PREFERRED_SHELL_SCRIPT: &str = r#"
pick_shell() {
  if [ -x /bin/zsh ] || command -v zsh >/dev/null 2>&1; then echo zsh -il
  elif [ -x /bin/bash ] || command -v bash >/dev/null 2>&1; then echo bash -il
  else echo sh -i
  fi
}
cmd=$(pick_shell)
if command -v script >/dev/null 2>&1; then
  exec script -q -c "$cmd" /dev/null
fi
exec $cmd
"#;

/// Run a login shell inside the node root mounted at `/host`.
/// `script` allocates a PTY in the alpine debug container before chroot.
const NODE_HOST_SHELL_SCRIPT: &str = r#"
if [ ! -d /host ]; then
  echo "node debug pod is missing /host mount" >&2
  exit 1
fi
host_shell='
if [ -x /bin/bash ] || command -v bash >/dev/null 2>&1; then exec bash -il
elif [ -x /bin/zsh ] || command -v zsh >/dev/null 2>&1; then exec zsh -il
else exec /bin/sh -i
fi
'
if command -v script >/dev/null 2>&1; then
  exec script -q -c "chroot /host /bin/sh -lc \"$host_shell\"" /dev/null
fi
exec chroot /host /bin/sh -lc "$host_shell"
"#;

fn append_unique_path(paths: &mut Vec<String>, value: String) {
    if value.trim().is_empty() {
        return;
    }
    if !paths.iter().any(|existing| existing == &value) {
        paths.push(value);
    }
}

fn host_shell_path(home: &str) -> String {
    let mut entries = Vec::<String>::new();

    if let Ok(tool_dir) = env::var("PERTISK_TOOL_BIN_DIR") {
        append_unique_path(&mut entries, tool_dir);
    }

    if let Ok(extra_dirs) = env::var("PERTISK_BUNDLED_BIN_DIRS") {
        for entry in extra_dirs.split(':').map(str::trim).filter(|entry| !entry.is_empty()) {
            append_unique_path(&mut entries, entry.to_string());
        }
    }

    if let Ok(existing_path) = env::var("PATH") {
        for entry in existing_path.split(':').map(str::trim).filter(|entry| !entry.is_empty()) {
            append_unique_path(&mut entries, entry.to_string());
        }
    }

    for entry in [
        format!("{home}/.local/bin"),
        format!("{home}/.cargo/bin"),
        "/opt/homebrew/bin".to_string(),
        "/opt/homebrew/sbin".to_string(),
        "/usr/local/bin".to_string(),
        "/usr/local/sbin".to_string(),
        "/usr/bin".to_string(),
        "/usr/sbin".to_string(),
        "/bin".to_string(),
        "/sbin".to_string(),
    ] {
        append_unique_path(&mut entries, entry);
    }

    entries.join(":")
}

struct HostShellSpec {
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    cwd: String,
}

fn host_shell_program(configured: &str) -> String {
    let configured_is_zsh = std::path::Path::new(configured)
        .file_name()
        .and_then(|name| name.to_str())
        == Some("zsh");
    let mut candidates = Vec::new();
    if configured_is_zsh {
        candidates.push(configured);
    }
    candidates.extend(["/bin/zsh", "/opt/homebrew/bin/zsh", configured, "/bin/bash", "/bin/sh"]);
    candidates
        .into_iter()
        .find(|candidate| !candidate.is_empty() && std::path::Path::new(candidate).is_file())
        .unwrap_or("/bin/sh")
        .to_string()
}

fn prepare_zsh_dotdir() -> Option<String> {
    let dir = std::env::temp_dir().join(format!("pertisk-zsh-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let files = [
        (
            ".zshenv",
            "unsetopt HIST_FCNTL_LOCK\n\
             # The sandbox cannot create ~/.zsh_history.LOCK. Keep history in ZDOTDIR.\n\
             if [[ -n ${ZDOTDIR:-} ]]; then\n\
               export HISTFILE=\"$ZDOTDIR/.zsh_history\"\n\
               if [[ -r \"$HOME/.zsh_history\" && ! -s \"$HISTFILE\" ]]; then\n\
                 cp \"$HOME/.zsh_history\" \"$HISTFILE\" 2>/dev/null || true\n\
               fi\n\
             fi\n\
             if [[ -r \"$HOME/.zshenv\" ]]; then\n  source \"$HOME/.zshenv\"\nfi\n\
             unsetopt HIST_FCNTL_LOCK\n\
             [[ -n ${ZDOTDIR:-} ]] && export HISTFILE=\"$ZDOTDIR/.zsh_history\"\n",
        ),
        (
            ".zprofile",
            "if [[ -r \"$HOME/.zprofile\" ]]; then\n  source \"$HOME/.zprofile\"\nfi\n",
        ),
        (
            ".zlogin",
            "if [[ -r \"$HOME/.zlogin\" ]]; then\n  source \"$HOME/.zlogin\"\nfi\n",
        ),
        (
            ".zshrc",
            // Job control is unavailable in the sandbox, so Powerlevel10k's gitstatus
            // worker fails. ~/.p10k.zsh clears POWERLEVEL9K_* on reload, so set the
            // flag again. History must stay in ZDOTDIR: zsh locks ~/.zsh_history by
            // creating ~/.zsh_history.LOCK, which the sandbox rejects.
            "typeset -g POWERLEVEL9K_DISABLE_GITSTATUS=true\n\
             typeset -g POWERLEVEL9K_INSTANT_PROMPT=off\n\
             unsetopt HIST_FCNTL_LOCK\n\
             [[ -n ${ZDOTDIR:-} ]] && export HISTFILE=\"$ZDOTDIR/.zsh_history\"\n\
             if [[ -r \"$HOME/.zshrc\" ]]; then\n  source \"$HOME/.zshrc\"\nfi\n\
             typeset -g POWERLEVEL9K_DISABLE_GITSTATUS=true\n\
             typeset -g POWERLEVEL9K_INSTANT_PROMPT=off\n\
             function _p9k_worker_start { return 0 }\n\
             unsetopt HIST_FCNTL_LOCK\n\
             setopt PROMPT_CR PROMPT_SP\n\
             PROMPT_EOL_MARK=\n\
             typeset -g POWERLEVEL9K_DIR_SHOW_WRITABLE=false\n\
             function pertisk_fix_prompt() {\n\
               setopt PROMPT_CR PROMPT_SP\n\
               PROMPT_EOL_MARK=\n\
               typeset -g POWERLEVEL9K_DISABLE_GITSTATUS=true\n\
               typeset -g POWERLEVEL9K_INSTANT_PROMPT=off\n\
               typeset -g POWERLEVEL9K_DIR_SHOW_WRITABLE=false\n\
             }\n\
             autoload -Uz add-zsh-hook\n\
             add-zsh-hook precmd pertisk_fix_prompt\n\
             [[ -n ${ZDOTDIR:-} ]] && export HISTFILE=\"$ZDOTDIR/.zsh_history\"\n\
             if [[ -n \"$PERTISK_TOOL_BIN_DIR\" ]]; then\n\
               case \":$PATH:\" in\n\
                 *:$PERTISK_TOOL_BIN_DIR:*) ;;\n\
                 *) export PATH=\"$PERTISK_TOOL_BIN_DIR:$PATH\" ;;\n\
               esac\n\
             fi\n",
        ),
    ];
    for (name, contents) in files {
        std::fs::write(dir.join(name), contents).ok()?;
    }
    Some(dir.to_string_lossy().into_owned())
}

fn host_shell_spec() -> HostShellSpec {
    let home = env::var("HOME").unwrap_or_else(|_| "/home/appuser".to_string());
    let configured = env::var("SHELL").unwrap_or_default();
    let program = host_shell_program(&configured);
    let is_zsh = std::path::Path::new(&program)
        .file_name()
        .and_then(|name| name.to_str())
        == Some("zsh");

    let mut env_pairs = vec![
        ("HOME".to_string(), home.clone()),
        ("SHELL".to_string(), program.clone()),
        ("PATH".to_string(), host_shell_path(&home)),
        ("TERM".to_string(), "xterm-256color".to_string()),
        ("LANG".to_string(), "en_US.UTF-8".to_string()),
    ];
    if is_zsh {
        if let Some(dotdir) = prepare_zsh_dotdir() {
            env_pairs.push(("ZDOTDIR".to_string(), dotdir));
            env_pairs.push(("SHELL_SESSIONS_DISABLE".to_string(), "1".to_string()));
        }
    }
    if let Ok(tool_dir) = env::var("PERTISK_TOOL_BIN_DIR") {
        if !tool_dir.trim().is_empty() {
            env_pairs.push(("PERTISK_TOOL_BIN_DIR".to_string(), tool_dir));
        }
    }
    if let Ok(bundled_dirs) = env::var("PERTISK_BUNDLED_BIN_DIRS") {
        if !bundled_dirs.trim().is_empty() {
            env_pairs.push(("PERTISK_BUNDLED_BIN_DIRS".to_string(), bundled_dirs));
        }
    }
    if let Some(ctx) = active_kube_context() {
        env_pairs.push(("KUBE_CONTEXT".to_string(), ctx));
    }
    if let Some(kubeconfig) = kubeconfig_with_context_override() {
        env_pairs.push(("KUBECONFIG".to_string(), kubeconfig));
    } else if let Ok(existing) = env::var("KUBECONFIG") {
        if !existing.trim().is_empty() {
            env_pairs.push(("KUBECONFIG".to_string(), existing));
        }
    }

    let args = if is_zsh {
        vec!["-i".to_string(), "-l".to_string(), "-o".to_string(), "NO_HIST_FCNTL_LOCK".to_string()]
    } else {
        vec!["-i".to_string()]
    };
    HostShellSpec {
        program,
        args,
        env: env_pairs,
        cwd: home,
    }
}

fn apply_host_shell_env(cmd: &mut CommandBuilder, spec: &HostShellSpec) {
    for arg in &spec.args {
        cmd.arg(arg);
    }
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
}

fn node_debug_namespace() -> String {
    env::var("NODE_DEBUG_NAMESPACE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            env::var("POD_NAMESPACE")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .unwrap_or_else(|| "default".to_string())
}

/// Returns the Kubernetes context configured for this backend process, if any.
/// The sidecar passes the user-selected context via the KUBE_CONTEXT env var.
fn active_kube_context() -> Option<String> {
    env::var("KUBE_CONTEXT")
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// Build a KUBECONFIG value that makes kubectl use the app-selected context.
///
/// If KUBE_CONTEXT is set, we ensure the default kubeconfig (~/.kube/config) is included
/// in the KUBECONFIG path list, and write a small override file that sets current-context.
/// This ensures that contexts imported via omnictl (which merges into ~/.kube/config) are
/// accessible even if the user's shell startup scripts modify KUBECONFIG.
///
/// Returns None if no context override is needed (no KUBE_CONTEXT set).
fn kubeconfig_with_context_override() -> Option<String> {
    let ctx = active_kube_context()?;
    let content = format!("apiVersion: v1\nkind: Config\ncurrent-context: {ctx}\n");
    let override_path = std::env::temp_dir()
        .join(format!(".pertisk-kube-ctx-{}.yaml", std::process::id()));
    std::fs::write(&override_path, content).ok()?;
    let override_str = override_path.to_string_lossy().into_owned();
    
    // Always ensure ~/.kube/config is in the list (where omnictl merges by default)
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_string());
    let default_config = format!("{}/.kube/config", home);
    
    let existing = env::var("KUBECONFIG").unwrap_or_default();
    let mut parts: Vec<String> = existing.split(':')
        .filter(|p| !p.trim().is_empty())
        .map(|p| p.to_string())
        .collect();
    
    // Add default config if not already present
    if !parts.iter().any(|p| p.contains(".kube/config")) {
        parts.push(default_config);
    }
    
    // Prepend override
    parts.insert(0, override_str);
    
    // Build final KUBECONFIG with override first, so its current-context wins
    Some(parts.join(":"))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMessage {
    Subscribe { resource: String },
    Unsubscribe { resource: String },
    Ping,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerMessage {
    ResourceUpdate {
        resource: String,
        action: String,
        data: serde_json::Value,
    },
    Error {
        message: String,
    },
    Subscribed {
        resource: String,
    },
    Unsubscribed {
        resource: String,
    },
    Pong,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExecQuery {
    pub namespace: String,
    pub pod: String,
    pub container: Option<String>,
}

fn exec_target_label(query: &ExecQuery) -> String {
    match &query.container {
        Some(container) => format!("{}/{}:{}", query.namespace, query.pod, container),
        None => format!("{}/{}", query.namespace, query.pod),
    }
}

fn append_exec_output_log(buffer: &Mutex<String>, chunk: &str) {
    const MAX_EXEC_OUTPUT_LOG_CHARS: usize = 4096;
    if let Ok(mut log) = buffer.lock() {
        log.push_str(chunk);
        let char_count = log.chars().count();
        if char_count > MAX_EXEC_OUTPUT_LOG_CHARS {
            let skip = char_count - MAX_EXEC_OUTPUT_LOG_CHARS;
            *log = log.chars().skip(skip).collect();
        }
    }
}

fn summarize_exec_output(output: &str) -> String {
    let cleaned: String = output
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let char_count = trimmed.chars().count();
    if char_count > 500 {
        let truncated: String = trimmed.chars().take(500).collect();
        format!("{truncated}...")
    } else {
        trimmed
    }
}

fn looks_like_kubectl_exec_failure(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("error:")
        || lower.contains("unhandled error")
        || lower.contains("websocket: close")
        || lower.contains("upgrade request required")
        || lower.contains("unable to use a tty")
}

#[derive(Debug, Clone, Deserialize)]
pub struct PodLogsQuery {
    pub container: Option<String>,
    pub tail_lines: Option<i64>,
    pub follow: Option<bool>,
}

fn parse_resize_message(text: &str) -> Option<(u16, u16)> {
    let json = serde_json::from_str::<serde_json::Value>(text).ok()?;
    if json.get("type").and_then(|value| value.as_str()) != Some("resize") {
        return None;
    }

    let cols = json.get("cols").and_then(|value| value.as_u64())?;
    let rows = json.get("rows").and_then(|value| value.as_u64())?;

    if cols == 0 || rows == 0 {
        return None;
    }

    let cols = u16::try_from(cols).ok()?;
    let rows = u16::try_from(rows).ok()?;

    Some((cols, rows))
}

enum ShellSession {
    Pty {
        master: Box<dyn MasterPty + Send>,
        reader: Box<dyn std::io::Read + Send>,
        writer: Box<dyn std::io::Write + Send>,
        /// When set, delete this namespaced pod after the session ends (node debug).
        cleanup_pod: Option<(String, String)>,
    },
    Piped {
        child: Child,
        stdin: ChildStdin,
        stdout: ChildStdout,
        stderr: ChildStderr,
    },
    KubeExec {
        attached: AttachedProcess,
        /// When set, delete this namespaced pod after the exec session ends (node debug).
        cleanup_pod: Option<(String, String)>,
    },
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
) -> Response {
    info!("New WebSocket connection request");
    ws.on_upgrade(|socket| handle_socket(socket, state))
}

pub async fn exec_ws_handler(
    ws: WebSocketUpgrade,
    Query(query): Query<ExecQuery>,
    State(state): State<AppState>,
) -> Response {
    info!(
        "New exec websocket request: namespace={}, pod={}, container={:?}",
        query.namespace, query.pod, query.container
    );

    ws.on_upgrade(move |socket| handle_exec_socket(socket, query, state))
}

pub async fn pod_logs_ws_handler(
    ws: WebSocketUpgrade,
    Path((namespace, name)): Path<(String, String)>,
    Query(query): Query<PodLogsQuery>,
    State(state): State<AppState>,
) -> Response {
    info!(
        "New pod logs websocket request: namespace={}, pod={}, container={:?}",
        namespace, name, query.container
    );

    ws.on_upgrade(move |socket| handle_pod_logs_socket(socket, namespace, name, query, state))
}

async fn handle_pod_logs_socket(
    socket: WebSocket,
    namespace: String,
    pod_name: String,
    query: PodLogsQuery,
    state: AppState,
) {
    use futures_util::AsyncBufReadExt;
    use k8s_openapi::api::core::v1::Pod;
    use kube::api::LogParams;

    if let Some(message) = placeholder_error_message(&state).await {
        let (mut sender, _) = socket.split();
        let _ = sender
            .send(Message::Text(format!("[error] {message}")))
            .await;
        return;
    }

    let api: Api<Pod> = Api::namespaced(state.kube_client().await, &namespace);
    let follow = query.follow.unwrap_or(true);
    let log_params = LogParams {
        container: query.container.clone(),
        tail_lines: query.tail_lines.or(Some(200)),
        timestamps: true,
        follow,
        ..Default::default()
    };

    let (mut ws_sender, mut ws_receiver) = socket.split();

    let mut log_stream = match api.log_stream(&pod_name, &log_params).await {
        Ok(stream) => stream,
        Err(err) => {
            let _ = ws_sender
                .send(Message::Text(format!(
                    "[error] Failed to open log stream: {err}"
                )))
                .await;
            return;
        }
    };

    let send_task = tokio::spawn(async move {
        let mut line = String::new();
        loop {
            line.clear();
            match log_stream.read_line(&mut line).await {
                Ok(0) => break,
                Ok(_) => {
                    if ws_sender.send(Message::Text(line.clone())).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = ws_sender
                        .send(Message::Text(format!("[error] Log stream error: {err}")))
                        .await;
                    break;
                }
            }
        }
    });

    while let Some(msg) = ws_receiver.next().await {
        match msg {
            Ok(Message::Close(_)) | Err(_) => break,
            _ => {}
        }
    }

    send_task.abort();
}

async fn spawn_kube_exec_shell(
    query: &ExecQuery,
    state: &AppState,
    tx: &tokio::sync::mpsc::Sender<String>,
) -> Option<ShellSession> {
    use k8s_openapi::api::core::v1::Pod;

    if let Some(message) = placeholder_error_message(state).await {
        let _ = tx
            .send(format!("\r\n\u{1b}[1;31m{message}\u{1b}[0m\r\n"))
            .await;
        return None;
    }

    info!(
        "Starting kube exec shell: namespace={}, pod={}, container={:?}",
        query.namespace, query.pod, query.container
    );

    let api: Api<Pod> = Api::namespaced(state.kube_client().await, &query.namespace);
    // tty + stderr is rejected by kube-rs (and the Kubernetes API).
    let mut attach_params = AttachParams::interactive_tty();
    if let Some(container) = &query.container {
        attach_params.container = Some(container.clone());
    }

    let command = [
        "/bin/sh".to_string(),
        "-lc".to_string(),
        PREFERRED_SHELL_SCRIPT.to_string(),
    ];
    match api.exec(&query.pod, command, &attach_params).await {
        Ok(attached) => {
            info!("kube exec session opened successfully");
            Some(ShellSession::KubeExec {
                attached,
                cleanup_pod: None,
            })
        }
        Err(err) => {
            warn!(
                target = %exec_target_label(query),
                kube_context = ?active_kube_context(),
                error = %err,
                "kube exec failed; falling back to kubectl subprocess"
            );
            None
        }
    }
}

async fn spawn_kube_exec_node_shell(
    query: &ExecQuery,
    state: &AppState,
    tx: &tokio::sync::mpsc::Sender<String>,
) -> Option<ShellSession> {
    use k8s_openapi::api::core::v1::Pod;

    if let Some(message) = placeholder_error_message(state).await {
        let _ = tx
            .send(format!("\r\n\u{1b}[1;31m{message}\u{1b}[0m\r\n"))
            .await;
        return None;
    }

    let api: Api<Pod> = Api::namespaced(state.kube_client().await, &query.namespace);
    let mut attach_params = AttachParams::interactive_tty();
    if let Some(container) = &query.container {
        attach_params.container = Some(container.clone());
    }

    // Same argv shape as a normal pod shell (`sh -lc …`) so kube-rs WebSocket
    // exec matches the path that already works for cilium pods.
    let command = [
        "/bin/sh".to_string(),
        "-lc".to_string(),
        NODE_HOST_SHELL_SCRIPT.to_string(),
    ];
    match api.exec(&query.pod, command, &attach_params).await {
        Ok(attached) => {
            info!(
                pod = %query.pod,
                "kube exec into node debug pod opened successfully"
            );
            Some(ShellSession::KubeExec {
                attached,
                cleanup_pod: Some((query.namespace.clone(), query.pod.clone())),
            })
        }
        Err(err) => {
            warn!(
                target = %exec_target_label(query),
                error = %err,
                "kube exec into node debug pod failed"
            );
            let _ = tx
                .send(format!(
                    "\r\n\u{1b}[1;31mkube exec failed: {err}\u{1b}[0m\r\n"
                ))
                .await;
            None
        }
    }
}

async fn spawn_kubectl_node_debug_pty(
    query: &ExecQuery,
    pod_name: &str,
    tx: &tokio::sync::mpsc::Sender<String>,
) -> Option<ShellSession> {
    let pty_system = NativePtySystem::default();
    let pair = match pty_system.openpty(PtySize {
        rows: 30,
        cols: 120,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(pair) => pair,
        Err(err) => {
            error!("Failed to create PTY for node debug exec: {}", err);
            let _ = tx
                .send(format!(
                    "\r\n\u{1b}[1;31mFailed to create PTY: {}\u{1b}[0m\r\n",
                    err
                ))
                .await;
            return None;
        }
    };

    let mut cmd = CommandBuilder::new("kubectl");
    if let Some(ctx) = active_kube_context() {
        cmd.arg("--context");
        cmd.arg(ctx);
    }
    if let Some(kubeconfig) = kubeconfig_with_context_override() {
        cmd.env("KUBECONFIG", kubeconfig);
    } else if let Ok(kubeconfig) = env::var("KUBECONFIG") {
        if !kubeconfig.trim().is_empty() {
            cmd.env("KUBECONFIG", kubeconfig);
        }
    }
    cmd.arg("exec");
    cmd.arg("-i");
    cmd.arg("-t");
    cmd.arg("-n");
    cmd.arg(&query.namespace);
    cmd.arg(pod_name);
    if let Some(container) = &query.container {
        cmd.arg("-c");
        cmd.arg(container);
    }
    cmd.arg("--");
    cmd.arg("/bin/sh");
    cmd.arg("-lc");
    cmd.arg(NODE_HOST_SHELL_SCRIPT);
    cmd.env("TERM", "xterm-256color");

    if let Err(err) = pair.slave.spawn_command(cmd) {
        error!("Failed to spawn kubectl exec for node debug: {}", err);
        let _ = tx
            .send(format!(
                "\r\n\u{1b}[1;31mFailed to start kubectl exec: {}\u{1b}[0m\r\n",
                err
            ))
            .await;
        return None;
    }

    let reader = match pair.master.try_clone_reader() {
        Ok(r) => r,
        Err(err) => {
            error!("Failed to clone PTY reader: {}", err);
            return None;
        }
    };
    let writer = match pair.master.take_writer() {
        Ok(w) => w,
        Err(err) => {
            error!("Failed to take PTY writer: {}", err);
            return None;
        }
    };

    info!(pod = %pod_name, "kubectl node debug PTY spawned");
    Some(ShellSession::Pty {
        master: pair.master,
        reader,
        writer,
        cleanup_pod: Some((query.namespace.clone(), pod_name.to_string())),
    })
}

async fn spawn_host_shell(tx: &tokio::sync::mpsc::Sender<String>) -> Option<ShellSession> {
    let spec = host_shell_spec();
    info!(shell = %spec.program, "Connecting to host shell");

    if let Some(session) = spawn_host_pty_shell(&spec) {
        return Some(session);
    }

    warn!("Host PTY unavailable; opening a piped shell so commands such as ktail can still run");
    match spawn_host_piped_shell(&spec) {
        Ok(session) => Some(session),
        Err(err) => {
            error!("Failed to spawn host shell: {}", err);
            let _ = tx
                .send(format!(
                    "\r\n\u{1b}[1;31mFailed to spawn host shell: {err}\u{1b}[0m\r\n"
                ))
                .await;
            None
        }
    }
}

fn spawn_host_pty_shell(spec: &HostShellSpec) -> Option<ShellSession> {
    let pty_system = NativePtySystem::default();
    let pair = match pty_system.openpty(PtySize {
        rows: 30,
        cols: 120,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(pair) => pair,
        Err(err) => {
            warn!("Failed to create host PTY: {err}");
            return None;
        }
    };

    let mut cmd = CommandBuilder::new(spec.program.clone());
    cmd.cwd(&spec.cwd);
    apply_host_shell_env(&mut cmd, spec);
    if let Err(err) = pair.slave.spawn_command(cmd) {
        warn!("Failed to spawn host shell on PTY: {err}");
        return None;
    }

    let reader = match pair.master.try_clone_reader() {
        Ok(reader) => reader,
        Err(err) => {
            warn!("Failed to read host PTY: {err}");
            return None;
        }
    };
    let writer = match pair.master.take_writer() {
        Ok(writer) => writer,
        Err(err) => {
            warn!("Failed to write host PTY: {err}");
            return None;
        }
    };

    info!("PTY shell process spawned successfully");
    Some(ShellSession::Pty {
        master: pair.master,
        reader,
        writer,
        cleanup_pod: None,
    })
}

fn spawn_host_piped_shell(spec: &HostShellSpec) -> std::io::Result<ShellSession> {
    let mut cmd = Command::new(&spec.program);
    cmd.current_dir(&spec.cwd);
    cmd.args(&spec.args);
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn()?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| std::io::Error::other("host shell stdin was not piped"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("host shell stdout was not piped"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::other("host shell stderr was not piped"))?;

    info!("Piped host shell process spawned successfully");
    Ok(ShellSession::Piped {
        child,
        stdin,
        stdout,
        stderr,
    })
}

async fn spawn_exec_shell(
    query: &ExecQuery,
    state: &AppState,
    tx: &tokio::sync::mpsc::Sender<String>,
) -> Option<ShellSession> {
    info!(
        "Starting exec shell: namespace={}, pod={}, container={:?}",
        query.namespace, query.pod, query.container
    );

    if query.namespace == "host" && query.pod == "host" {
        return spawn_host_shell(tx).await;
    } else if query.namespace == "node" {
        // Create a privileged debug pod, then attach via kube exec (lasting TTY shell).
        info!("Connecting to node shell for node: {}", query.pod);
        let debug_namespace = node_debug_namespace();
        let mut cmd = Command::new("kubectl");
        if let Some(ctx) = active_kube_context() {
            cmd.arg("--context").arg(ctx);
        }
        if let Some(kubeconfig) = kubeconfig_with_context_override() {
            cmd.env("KUBECONFIG", kubeconfig);
        } else if let Ok(kubeconfig) = env::var("KUBECONFIG") {
            if !kubeconfig.trim().is_empty() {
                cmd.env("KUBECONFIG", kubeconfig);
            }
        }
        cmd.arg("debug")
            .arg("-n")
            .arg(&debug_namespace)
            .arg(format!("node/{}", query.pod))
            .arg("-q")
            .arg("--profile=sysadmin")
            .arg("--image=alpine")
            .arg("--attach=false")
            .arg("--rm=false");

        let output = match cmd.output().await {
            Ok(output) => output,
            Err(err) => {
                error!("Failed to spawn kubectl debug node: {}", err);
                let _ = tx
                    .send(format!(
                        "\r\n\u{1b}[1;31mFailed to start node shell: {}\u{1b}[0m\r\n",
                        err
                    ))
                    .await;
                return None;
            }
        };
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            error!(
                "kubectl debug node failed: status={:?} stderr={} stdout={}",
                output.status.code(),
                stderr,
                stdout
            );
            let _ = tx
                .send(format!(
                    "\r\n\u{1b}[1;31mFailed to create node debug pod:\u{1b}[0m\r\n{stderr}{stdout}\r\n"
                ))
                .await;
            return None;
        }
        let pod_name = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(str::to_string)
            .or_else(|| {
                extract_debug_pod_name(&String::from_utf8_lossy(&output.stderr))
            });
        let Some(pod_name) = pod_name else {
            let _ = tx
                .send(
                    "\r\n\u{1b}[1;31mkubectl debug did not report a pod name\u{1b}[0m\r\n"
                        .to_string(),
                )
                .await;
            return None;
        };
        info!(pod = %pod_name, "Node debug pod created; opening kube exec shell");
        let exec_query = ExecQuery {
            namespace: debug_namespace.clone(),
            pod: pod_name.clone(),
            container: Some("debugger".into()),
        };
        if let Some(session) = spawn_kube_exec_node_shell(&exec_query, state, tx).await {
            return Some(session);
        }
        // kube-rs WebSocket exec often fails against HTTP/3-only clusters; fall back
        // to kubectl exec on a local PTY (same path as regular pod shells).
        warn!(
            pod = %pod_name,
            "kube exec into node debug pod failed; falling back to kubectl PTY"
        );
        if let Some(session) =
            spawn_kubectl_node_debug_pty(&exec_query, &pod_name, tx).await
        {
            return Some(session);
        }
        let _ = tx
            .send(
                "\r\n\u{1b}[1;31mFailed to exec into node debug pod\u{1b}[0m\r\n"
                    .to_string(),
            )
            .await;
        cleanup_node_debug_pod(Some(pod_name)).await;
        None
    } else {
        if let Some(session) = spawn_kube_exec_shell(query, state, tx).await {
            return Some(session);
        }

        // Fallback: kubectl exec via local PTY when native kube exec is unavailable.
        let pty_system = NativePtySystem::default();
        let pair = match pty_system.openpty(PtySize {
            rows: 30,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        }) {
            Ok(pair) => pair,
            Err(err) => {
                error!("Failed to create PTY for kubectl exec: {}", err);
                let _ = tx
                    .send(format!(
                        "\r\n\u{1b}[1;31mFailed to create PTY: {}\u{1b}[0m\r\n",
                        err
                    ))
                    .await;
                return None;
            }
        };

        let mut cmd = CommandBuilder::new("kubectl");
        if let Some(ctx) = active_kube_context() {
            cmd.arg("--context");
            cmd.arg(ctx);
        }
        cmd.arg("exec");
        cmd.arg("-i");
        cmd.arg("-t"); // Works now — we have a real local PTY
        cmd.arg("-n");
        cmd.arg(&query.namespace);
        cmd.arg(&query.pod);

        if let Some(container) = &query.container {
            cmd.arg("-c");
            cmd.arg(container);
        }

        cmd.arg("--");
        cmd.arg("/bin/sh");
        cmd.arg("-lc");
        cmd.arg(PREFERRED_SHELL_SCRIPT);
        cmd.env("TERM", "xterm-256color");
        // Ensure kubectl in the exec session targets the correct cluster/context,
        // including Omni contexts merged into ~/.kube/config.
        if let Some(kubeconfig) = kubeconfig_with_context_override() {
            cmd.env("KUBECONFIG", kubeconfig);
        } else if let Ok(kubeconfig) = env::var("KUBECONFIG") {
            if !kubeconfig.trim().is_empty() {
                cmd.env("KUBECONFIG", kubeconfig);
            }
        }

        if let Err(err) = pair.slave.spawn_command(cmd) {
            error!("Failed to spawn kubectl exec: {}", err);
            let _ = tx
                .send(format!(
                    "\r\n\u{1b}[1;31mFailed to start kubectl exec: {}\u{1b}[0m\r\n",
                    err
                ))
                .await;
            return None;
        }

        info!("kubectl exec PTY process spawned successfully");

        let reader = match pair.master.try_clone_reader() {
            Ok(r) => r,
            Err(err) => {
                error!("Failed to clone PTY reader: {}", err);
                return None;
            }
        };
        let writer = match pair.master.take_writer() {
            Ok(w) => w,
            Err(err) => {
                error!("Failed to take PTY writer: {}", err);
                return None;
            }
        };

        Some(ShellSession::Pty {
            master: pair.master,
            reader,
            writer,
            cleanup_pod: None,
        })
    }
}

fn extract_debug_pod_name(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let trimmed = line.trim();
        let rest = trimmed.strip_prefix("Creating debugging pod ")?;
        rest.split_whitespace().next().map(str::to_string)
    })
}

async fn cleanup_node_debug_pod(pod_name: Option<String>) {
    let Some(pod_name) = pod_name else {
        return;
    };
    let debug_namespace = node_debug_namespace();

    let mut cmd = Command::new("kubectl");
    if let Some(ctx) = active_kube_context() {
        cmd.arg("--context").arg(ctx);
    }
    if let Some(kubeconfig) = kubeconfig_with_context_override() {
        cmd.env("KUBECONFIG", kubeconfig);
    }
    // pertisk kubectl only supports: delete pod NAME -n NS (no --ignore-not-found / --wait).
    let result = cmd
        .arg("delete")
        .arg("pod")
        .arg(&pod_name)
        .arg("-n")
        .arg(&debug_namespace)
        .output()
        .await;

    match result {
        Ok(output) if output.status.success() => {
            info!("Deleted node debug pod: {}", pod_name);
        }
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // Already gone is fine.
            if stderr.contains("not found") || stderr.contains("NotFound") {
                info!("Node debug pod {} already gone", pod_name);
            } else {
                warn!(
                    "Failed deleting node debug pod {}: exit {:?} stderr={}",
                    pod_name,
                    output.status.code(),
                    stderr.trim()
                );
            }
        }
        Err(err) => {
            warn!("Failed deleting node debug pod {}: {}", pod_name, err);
        }
    }
}

fn sanitize_piped_output(
    output: String,
    suppress_kubectl_debug_noise: bool,
    node_debug_pod_name: Option<&Arc<Mutex<Option<String>>>>,
) -> Option<String> {
    if let Some(pod_name) = extract_debug_pod_name(&output) {
        if let Some(shared_name) = node_debug_pod_name {
            if let Ok(mut slot) = shared_name.lock() {
                *slot = Some(pod_name);
            }
        }
    }

    if !suppress_kubectl_debug_noise {
        return if output.is_empty() { None } else { Some(output) };
    }

    let filtered_lines: Vec<&str> = output
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.starts_with("Creating debugging pod ")
                && !trimmed.starts_with("If you don't see a command prompt")
                && !trimmed.starts_with("warning: couldn't attach to pod/")
                && !trimmed.starts_with("Unable to use a TTY")
        })
        .collect();

    if filtered_lines.is_empty() {
        return None;
    }

    let mut filtered = filtered_lines.join("\n");
    if output.ends_with('\n') {
        filtered.push('\n');
    }

    if filtered.trim().is_empty() {
        None
    } else {
        Some(filtered)
    }
}

fn spawn_output_tasks(
    mut child_stdout: ChildStdout,
    mut child_stderr: ChildStderr,
    tx: tokio::sync::mpsc::Sender<String>,
    suppress_kubectl_debug_noise: bool,
    node_debug_pod_name: Option<Arc<Mutex<Option<String>>>>,
) -> (JoinHandle<()>, JoinHandle<()>) {
    let tx_stdout = tx.clone();
    let node_debug_pod_name_stdout = node_debug_pod_name.clone();
    let stdout_task = tokio::spawn(async move {
        let mut buffer = [0_u8; 4096];
        loop {
            match child_stdout.read(&mut buffer).await {
                Ok(0) => break,
                Ok(n) => {
                    let output = String::from_utf8_lossy(&buffer[..n]).to_string();
                    let Some(output) = sanitize_piped_output(
                        output,
                        suppress_kubectl_debug_noise,
                        node_debug_pod_name_stdout.as_ref(),
                    ) else {
                        continue;
                    };
                    if tx_stdout.send(output).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = tx_stdout
                        .send(format!("\r\n\u{1b}[1;31mstdout error: {}\u{1b}[0m\r\n", err))
                        .await;
                    break;
                }
            }
        }
    });

    let tx_stderr = tx.clone();
    let node_debug_pod_name_stderr = node_debug_pod_name;
    let stderr_task = tokio::spawn(async move {
        let mut buffer = [0_u8; 4096];
        loop {
            match child_stderr.read(&mut buffer).await {
                Ok(0) => break,
                Ok(n) => {
                    let output = String::from_utf8_lossy(&buffer[..n]).to_string();
                    let Some(output) = sanitize_piped_output(
                        output,
                        suppress_kubectl_debug_noise,
                        node_debug_pod_name_stderr.as_ref(),
                    ) else {
                        continue;
                    };
                    if tx_stderr.send(output).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = tx_stderr
                        .send(format!("\r\n\u{1b}[1;31mstderr error: {}\u{1b}[0m\r\n", err))
                        .await;
                    break;
                }
            }
        }
    });

    (stdout_task, stderr_task)
}

async fn handle_exec_socket(socket: WebSocket, query: ExecQuery, state: AppState) {
    let (mut ws_sender, mut ws_receiver) = socket.split();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(256);

    let ws_send_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if ws_sender.send(Message::Text(msg)).await.is_err() {
                break;
            }
        }
    });

    let session = match spawn_exec_shell(&query, &state, &tx).await {
        Some(session) => session,
        None => {
            error!(
                target = %exec_target_label(&query),
                kube_context = ?active_kube_context(),
                "Exec shell session failed to start"
            );
            drop(tx);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(1), ws_send_task).await;
            return;
        }
    };

    match session {
        ShellSession::Pty {
            master,
            reader,
            writer,
            cleanup_pod,
        } => {
            handle_pty_session(ws_receiver, master, reader, writer, tx.clone(), &query).await;
            if let Some((_ns, pod_name)) = cleanup_pod {
                cleanup_node_debug_pod(Some(pod_name)).await;
            }
        }
        ShellSession::KubeExec {
            attached,
            cleanup_pod,
        } => {
            handle_kube_exec_session(ws_receiver, attached, tx.clone(), &query).await;
            if let Some((_ns, pod_name)) = cleanup_pod {
                cleanup_node_debug_pod(Some(pod_name)).await;
            }
        }
        ShellSession::Piped { mut child, mut stdin, stdout, stderr } => {
            // Keep live shell output byte-faithful to avoid line-break corruption in chunked streams.
            // kubectl debug banners are suppressed via -q for node sessions.
            let suppress_kubectl_debug_noise = false;
            let mut node_debug_pod_name = if query.namespace == "node" {
                Some(Arc::new(Mutex::new(None)))
            } else {
                None
            };
            let (mut stdout_task, mut stderr_task) =
                spawn_output_tasks(
                    stdout,
                    stderr,
                    tx.clone(),
                    suppress_kubectl_debug_noise,
                    node_debug_pod_name.clone(),
                );

            while let Some(message) = ws_receiver.next().await {
                match message {
                    Ok(Message::Text(text)) => {
                        if text == "\u{3}" {
                            let _ = child.kill().await;
                            stdout_task.abort();
                            stderr_task.abort();
                            let pod_name = node_debug_pod_name
                                .as_ref()
                                .and_then(|shared| shared.lock().ok().and_then(|slot| slot.clone()));
                            cleanup_node_debug_pod(pod_name).await;

                            let _ = tx.send("\r\n^C\r\n".to_string()).await;

                            match spawn_exec_shell(&query, &state, &tx).await {
                                Some(ShellSession::Piped { child: new_child, stdin: new_stdin, stdout: new_stdout, stderr: new_stderr }) => {
                                    child = new_child;
                                    stdin = new_stdin;
                                    node_debug_pod_name = if suppress_kubectl_debug_noise {
                                        Some(Arc::new(Mutex::new(None)))
                                    } else {
                                        None
                                    };
                                    let tasks = spawn_output_tasks(
                                        new_stdout,
                                        new_stderr,
                                        tx.clone(),
                                        suppress_kubectl_debug_noise,
                                        node_debug_pod_name.clone(),
                                    );
                                    stdout_task = tasks.0;
                                    stderr_task = tasks.1;
                                    continue;
                                }
                                _ => break,
                            }
                        }

                        if let Some(_) = parse_resize_message(&text) {
                            // For kubectl exec piped shells, resize is not directly supported
                            // The stty command would be echoed as visible input
                            // Only handle resize in the PTY case below
                            continue;
                        }

                        // A piped host shell has no tty, so the shell does not echo keystrokes.
                        if query.namespace == "host" && !text.is_empty() {
                            let visible = text.replace('\u{7f}', "\u{8} \u{8}").replace('\r', "\r\n");
                            let _ = tx.send(visible).await;
                        }

                        // In piped mode (no PTY), normalize CR to LF so commands execute with
                        // proper line breaks and output starts on a new line.
                        let normalized = text.replace('\r', "\n");
                        if stdin.write_all(normalized.as_bytes()).await.is_err() {
                            error!("Failed to write to stdin");
                            break;
                        }

                        if let Err(e) = stdin.flush().await {
                            error!("Failed to flush stdin: {}", e);
                            break;
                        }
                    }
                    Ok(Message::Binary(data)) => {
                        if stdin.write_all(&data).await.is_err() {
                            break;
                        }
                    }
                    Ok(Message::Close(_)) => break,
                    Ok(Message::Ping(_)) => {}
                    Ok(Message::Pong(_)) => {}
                    Err(err) => {
                        warn!("Exec websocket receive error: {}", err);
                        break;
                    }
                }
            }

            let _ = child.kill().await;
            stdout_task.abort();
            stderr_task.abort();
            let pod_name = node_debug_pod_name
                .as_ref()
                .and_then(|shared| shared.lock().ok().and_then(|slot| slot.clone()));
            cleanup_node_debug_pod(pod_name).await;
        }
    }

    ws_send_task.abort();

    info!(
        target = %exec_target_label(&query),
        kube_context = ?active_kube_context(),
        "Exec websocket closed"
    );
}

async fn handle_kube_exec_session(
    mut ws_receiver: futures_util::stream::SplitStream<WebSocket>,
    mut attached: AttachedProcess,
    tx: tokio::sync::mpsc::Sender<String>,
    query: &ExecQuery,
) {
    let target = exec_target_label(query);
    let kube_context = active_kube_context();
    let saw_output = Arc::new(AtomicBool::new(false));
    let saw_output_stdout = Arc::clone(&saw_output);
    let saw_output_stderr = Arc::clone(&saw_output);

    let mut stdin = match attached.stdin() {
        Some(stdin) => stdin,
        None => {
            error!(
                target = %target,
                kube_context = ?kube_context,
                "kube exec session missing stdin"
            );
            attached.abort();
            return;
        }
    };
    let mut terminal_size = attached.terminal_size();

    let mut stdout_task = attached.stdout().map(|mut stdout| {
        let tx_stdout = tx.clone();
        let saw_output_stdout = Arc::clone(&saw_output_stdout);
        tokio::spawn(async move {
            let mut buffer = [0_u8; 4096];
            loop {
                match stdout.read(&mut buffer).await {
                    Ok(0) => break,
                    Ok(n) => {
                        saw_output_stdout.store(true, Ordering::Relaxed);
                        let output = String::from_utf8_lossy(&buffer[..n]).to_string();
                        if tx_stdout.send(output).await.is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        saw_output_stdout.store(true, Ordering::Relaxed);
                        let _ = tx_stdout
                            .send(format!(
                                "\r\n\u{1b}[1;31mkube exec stdout error: {}\u{1b}[0m\r\n",
                                err
                            ))
                            .await;
                        break;
                    }
                }
            }
        })
    });

    let mut stderr_task = attached.stderr().map(|mut stderr| {
        let tx_stderr = tx.clone();
        let saw_output_stderr = Arc::clone(&saw_output_stderr);
        tokio::spawn(async move {
            let mut buffer = [0_u8; 4096];
            loop {
                match stderr.read(&mut buffer).await {
                    Ok(0) => break,
                    Ok(n) => {
                        saw_output_stderr.store(true, Ordering::Relaxed);
                        let output = String::from_utf8_lossy(&buffer[..n]).to_string();
                        if tx_stderr.send(output).await.is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        saw_output_stderr.store(true, Ordering::Relaxed);
                        let _ = tx_stderr
                            .send(format!(
                                "\r\n\u{1b}[1;31mkube exec stderr error: {}\u{1b}[0m\r\n",
                                err
                            ))
                            .await;
                        break;
                    }
                }
            }
        })
    });

    while let Some(message) = ws_receiver.next().await {
        match message {
            Ok(Message::Text(text)) => {
                if let Some((cols, rows)) = parse_resize_message(&text) {
                    if let Some(resize_tx) = terminal_size.as_mut() {
                        let _ = resize_tx
                            .send(TerminalSize {
                                width: cols,
                                height: rows,
                            })
                            .await;
                    }
                    continue;
                }

                if stdin.write_all(text.as_bytes()).await.is_err() {
                    error!("Failed to write to kube exec stdin");
                    break;
                }
                if let Err(err) = stdin.flush().await {
                    error!("Failed to flush kube exec stdin: {}", err);
                    break;
                }
            }
            Ok(Message::Binary(data)) => {
                if stdin.write_all(&data).await.is_err() {
                    break;
                }
                let _ = stdin.flush().await;
            }
            Ok(Message::Close(_)) => break,
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {}
            Err(err) => {
                warn!("kube exec websocket receive error: {}", err);
                break;
            }
        }
    }

    attached.abort();
    if let Some(task) = stdout_task.take() {
        task.abort();
    }
    if let Some(task) = stderr_task.take() {
        task.abort();
    }

    if !saw_output.load(Ordering::Relaxed) {
        error!(
            target = %target,
            kube_context = ?kube_context,
            "kube exec produced no output before session ended; \
             common causes: Omni/API proxy WebSocket exec breakage, RBAC, or pod not running"
        );
        let _ = tx
            .send(
                "\r\n\u{1b}[1;31m✗ Pod exec failed immediately.\u{1b}[0m\r\n\
                 \u{1b}[90mIf this cluster uses Omni behind pertisk-eproxy, deploy the latest eproxy \
                 (k8s exec WebSocket Host + channel.k8s.io forwarding).\u{1b}[0m\r\n"
                    .to_string(),
            )
            .await;
    }
}

async fn handle_pty_session(
    mut ws_receiver: futures_util::stream::SplitStream<WebSocket>,
    master: Box<dyn MasterPty + Send>,
    mut reader: Box<dyn std::io::Read + Send>,
    mut writer: Box<dyn std::io::Write + Send>,
    tx: tokio::sync::mpsc::Sender<String>,
    query: &ExecQuery,
) {
    let target = exec_target_label(query);
    let kube_context = active_kube_context();
    let saw_output = Arc::new(AtomicBool::new(false));
    let saw_output_reader = Arc::clone(&saw_output);
    let output_log = Arc::new(Mutex::new(String::new()));
    let output_log_reader = Arc::clone(&output_log);
    let tx_for_reader = tx.clone();
    // PTY output reading task (blocking I/O in separate thread)
    let read_task = tokio::task::spawn_blocking(move || {
        let mut buffer = [0u8; 4096];
        let mut read_error: Option<String> = None;

        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    saw_output_reader.store(true, Ordering::Relaxed);
                    let output = String::from_utf8_lossy(&buffer[..n]).to_string();
                    append_exec_output_log(&output_log_reader, &output);
                    if tx_for_reader.blocking_send(output).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    saw_output_reader.store(true, Ordering::Relaxed);
                    read_error = Some(err.to_string());
                    let _ = tx_for_reader.blocking_send(format!(
                        "\r\n\u{1b}[1;31mkubectl exec stream error: {}\u{1b}[0m\r\n",
                        err
                    ));
                    break;
                }
            }
        }
        read_error
    });

    // Handle WebSocket messages
    while let Some(message) = ws_receiver.next().await {
        match message {
            Ok(Message::Text(text)) => {
                if let Some((cols, rows)) = parse_resize_message(&text) {
                    // Handle terminal resize
                    info!("Resizing PTY to {}x{}", cols, rows);
                    if let Err(e) = master.resize(PtySize {
                        rows,
                        cols,
                        pixel_width: 0,
                        pixel_height: 0,
                    }) {
                        warn!("Failed to resize PTY: {}", e);
                    }
                    continue;
                }

                // Write input to PTY
                if let Err(e) = writer.write_all(text.as_bytes()) {
                    error!("Failed to write to PTY: {}", e);
                    break;
                }
                if let Err(e) = writer.flush() {
                    error!("Failed to flush PTY: {}", e);
                    break;
                }
            }
            Ok(Message::Binary(data)) => {
                if let Err(e) = writer.write_all(&data) {
                    error!("Failed to write binary to PTY: {}", e);
                    break;
                }
                let _ = writer.flush();
            }
            Ok(Message::Close(_)) => break,
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {}
            Err(err) => {
                warn!("PTY websocket receive error: {}", err);
                break;
            }
        }
    }

    let read_error = match read_task.await {
        Ok(err) => err,
        Err(join_err) => {
            error!(
                target = %target,
                kube_context = ?kube_context,
                join_error = %join_err,
                "kubectl exec PTY read task panicked or was cancelled"
            );
            Some(join_err.to_string())
        }
    };
    let output_snippet = output_log
        .lock()
        .map(|log| summarize_exec_output(&log))
        .unwrap_or_default();

    if let Some(err) = read_error {
        error!(
            target = %target,
            kube_context = ?kube_context,
            read_error = %err,
            output = %output_snippet,
            "kubectl exec PTY read failed"
        );
    } else if !saw_output.load(Ordering::Relaxed) {
        error!(
            target = %target,
            kube_context = ?kube_context,
            "kubectl exec produced no output before session ended; \
             common causes: Omni/API proxy WebSocket exec breakage, RBAC, or pod not running"
        );
        let _ = tx
            .send(
                "\r\n\u{1b}[1;31m✗ kubectl exec failed immediately.\u{1b}[0m\r\n\
                 \u{1b}[90mIf this cluster uses Omni behind pertisk-eproxy, check that the proxy \
                 forwards WebSocket exec streams (Host header + channel.k8s.io subprotocol).\u{1b}[0m\r\n"
                    .to_string(),
            )
            .await;
    } else if looks_like_kubectl_exec_failure(&output_snippet) {
        error!(
            target = %target,
            kube_context = ?kube_context,
            detail = %output_snippet,
            "kubectl exec failed"
        );
    }
}

async fn handle_socket(socket: WebSocket, state: AppState) {
    let (mut sender, mut receiver) = socket.split();
    let connection_id = uuid::Uuid::new_v4().to_string();
    
    info!("WebSocket connection established: {}", connection_id);

    let (tx, mut rx) = tokio::sync::mpsc::channel::<ServerMessage>(100);

    // Spawn task to send messages from channel to WebSocket
    let send_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if let Ok(json) = serde_json::to_string(&msg) {
                if sender.send(Message::Text(json)).await.is_err() {
                    break;
                }
            }
        }
    });

    // Watch tasks only notice a closed client when a send fails, which may never
    // happen on a quiet resource, so they are aborted explicitly.
    let mut watches: std::collections::HashMap<String, JoinHandle<()>> =
        std::collections::HashMap::new();

    // Handle incoming messages from client
    while let Some(msg) = receiver.next().await {
        match msg {
            Ok(Message::Text(text)) => {
                if let Ok(client_msg) = serde_json::from_str::<ClientMessage>(&text) {
                    match client_msg {
                        ClientMessage::Subscribe { resource } => {
                            info!("Client subscribing to {}", resource);
                            
                            // Send confirmation
                            let response = ServerMessage::Subscribed { resource: resource.clone() };
                            let _ = tx.send(response).await;

                            if let Some(old) = watches.remove(&resource) {
                                old.abort();
                            }

                            // Start watching resource based on type
                            let state_clone = state.clone();
                            let tx_clone = tx.clone();
                            let resource_clone = resource.clone();
                            
                            let handle = tokio::spawn(async move {
                                match resource_clone.as_str() {
                                    "pods" => watch_pods(state_clone, tx_clone).await,
                                    "namespaces" => watch_namespaces(state_clone, tx_clone).await,
                                    "deployments" => watch_deployments(state_clone, tx_clone).await,
                                    "statefulsets" => watch_fixed_dynamic(state_clone, tx_clone, "apps", "v1", "StatefulSet", "statefulsets", "statefulsets").await,
                                    "daemonsets" => watch_daemonsets(state_clone, tx_clone).await,
                                    "replicasets" => watch_replicasets(state_clone, tx_clone).await,
                                    "jobs" => watch_fixed_dynamic(state_clone, tx_clone, "batch", "v1", "Job", "jobs", "jobs").await,
                                    "cronjobs" => watch_cronjobs(state_clone, tx_clone).await,
                                    "events" => watch_events(state_clone, tx_clone).await,
                                    "nodes" => watch_nodes(state_clone, tx_clone).await,
                                    "services" => watch_services(state_clone, tx_clone).await,
                                    "configmaps" => watch_configmaps(state_clone, tx_clone).await,
                                    "secrets" => watch_secrets(state_clone, tx_clone).await,
                                    "resourcequotas" => watch_resourcequotas(state_clone, tx_clone).await,
                                    "limitranges" => watch_limitranges(state_clone, tx_clone).await,
                                    "hpa" => watch_hpa(state_clone, tx_clone).await,
                                    "pdb" => watch_pdb(state_clone, tx_clone).await,
                                    "ingresses" => watch_ingresses(state_clone, tx_clone).await,
                                    "ingressclasses" => watch_ingressclasses(state_clone, tx_clone).await,
                                    "endpoints" => watch_endpoints(state_clone, tx_clone).await,
                                    "networkpolicies" => watch_networkpolicies(state_clone, tx_clone).await,
                                    "persistentvolumes" => watch_persistentvolumes(state_clone, tx_clone).await,
                                    "persistentvolumeclaims" => watch_persistentvolumeclaims(state_clone, tx_clone).await,
                                    "storageclasses" => watch_storageclasses(state_clone, tx_clone).await,
                                    "serviceaccounts" => watch_serviceaccounts(state_clone, tx_clone).await,
                                    "clusterroles" => watch_clusterroles(state_clone, tx_clone).await,
                                    "clusterrolebindings" => watch_clusterrolebindings(state_clone, tx_clone).await,
                                    "roles" => watch_roles(state_clone, tx_clone).await,
                                    "rolebindings" => watch_rolebindings(state_clone, tx_clone).await,
                                    "priorityclasses" => watch_priorityclasses(state_clone, tx_clone).await,
                                    "runtimeclasses" => watch_runtimeclasses(state_clone, tx_clone).await,
                                    "leases" => watch_leases(state_clone, tx_clone).await,
                                    "helmreleases" => watch_helmreleases(state_clone, tx_clone).await,
                                    "mwc" => watch_mwcs(state_clone, tx_clone).await,
                                    "vwc" => watch_vwcs(state_clone, tx_clone).await,
                                    "crds" => watch_crds(state_clone, tx_clone).await,
                                    "resourceclaims" | "resourceclaimtemplates" | "deviceclasses" | "devicetaintrules" | "podgroups" | "schedulingworkloads" | "storageversionmigrations" => {
                                        watch_k8s137_resource(state_clone, tx_clone, &resource_clone).await;
                                    }
                                    _ if resource_clone.starts_with("customresources/") => {
                                        let crd_name = resource_clone.strip_prefix("customresources/").unwrap_or("").to_string();
                                        if crd_name.is_empty() {
                                            let _ = tx_clone.send(ServerMessage::Error { message: "customresources/ requires CRD name".into() }).await;
                                        } else {
                                            watch_custom_resources(state_clone, tx_clone, &resource_clone, &crd_name).await;
                                        }
                                    }
                                    _ => {
                                        error!("Unknown resource type: {}", resource_clone);
                                        let msg = ServerMessage::Error {
                                            message: format!("Unknown resource type: {}", resource_clone),
                                        };
                                        let _ = tx_clone.send(msg).await;
                                    }
                                }
                            });
                            watches.insert(resource, handle);
                        }
                        ClientMessage::Unsubscribe { resource } => {
                            info!("Client unsubscribing from {}", resource);
                            if let Some(handle) = watches.remove(&resource) {
                                handle.abort();
                            }
                            let response = ServerMessage::Unsubscribed { resource };
                            let _ = tx.send(response).await;
                        }
                        ClientMessage::Ping => {
                            let response = ServerMessage::Pong;
                            let _ = tx.send(response).await;
                        }
                    }
                }
            }
            Ok(Message::Close(_)) => {
                info!("WebSocket connection closed: {}", connection_id);
                break;
            }
            Ok(Message::Ping(_)) => {
                // Echo pong - this is handled automatically by axum
                let _ = tx.send(ServerMessage::Pong).await;
            }
            Err(e) => {
                warn!("WebSocket error: {}", e);
                break;
            }
            _ => {}
        }
    }

    for (_, handle) in watches.drain() {
        handle.abort();
    }
    send_task.abort();
    info!("WebSocket handler completed: {}", connection_id);
}

async fn watch_pods(
    state: AppState,
    tx: tokio::sync::mpsc::Sender<ServerMessage>,
) {
    use kube::api::{DynamicObject, ListParams};

    if let Some(message) = placeholder_error_message(&state).await {
        let _ = tx.send(ServerMessage::Error { message }).await;
        return;
    }

    let client = state.kube_client().await;
    let pod_resource = ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk("", "v1", "Pod"), "pods");
    let api: Api<DynamicObject> = Api::all_with(client, &pod_resource);
    
    // First, send all existing pods (excluding those marked for deletion)
    info!("Fetching initial pod list...");
    match api.list(&ListParams::default()).await {
        Ok(pod_list) => {
            let total_pods = pod_list.items.len();
            let active_pods: Vec<_> = pod_list.items.into_iter()
                .filter(|pod| pod.metadata.deletion_timestamp.is_none())
                .collect();
            
            info!("Sending {} active pods (excluded {} terminating pods)", 
                  active_pods.len(), 
                  total_pods - active_pods.len());
            
            for pod in active_pods {
                let pod_data = serde_json::to_value(&pod).unwrap_or_default();
                
                let msg = ServerMessage::ResourceUpdate {
                    resource: "pods".to_string(),
                    action: "ADDED".to_string(),
                    data: pod_data,
                };

                if tx.send(msg).await.is_err() {
                    return; // Client disconnected
                }
            }
        }
        Err(e) => {
            if is_forbidden_or_missing_api(&e) {
                warn!("Skipping pod watch initialization due to unavailable/forbidden API: {}", e);
                return;
            }
            error!("Failed to fetch initial pod list: {}", e);
            let msg = ServerMessage::Error {
                message: format!("Failed to fetch initial pods: {}", e),
            };
            let _ = tx.send(msg).await;
            return;
        }
    }

    // Now watch for changes. If the watch stream drops due to transient network
    // issues, restart it so realtime pod updates keep flowing without page refresh.
    let mut retry_attempt: u32 = 0;
    let mut last_watch_error = String::new();
    loop {
        info!("Starting pod watch stream...");
        let mut stream = std::pin::Pin::from(Box::new(watcher(api.clone(), Default::default())));

        while let Some(result) = stream.next().await {
            match result {
                Ok(event) => {
                    retry_attempt = 0;
                    use kube::runtime::watcher::Event;

                    let (action, pod_opt) = match event {
                        Event::Applied(pod) => {
                            // Send terminating pods as MODIFIED so they show "Terminating" status
                            // They'll be removed by the DELETED event
                            ("MODIFIED", Some(pod))
                        }
                        Event::Deleted(pod) => ("DELETED", Some(pod)),
                        Event::Restarted(pods) => {
                            // Watcher restarted, send all active pods (skip terminating ones)
                            for pod in pods {
                                // Skip pods marked for deletion
                                if pod.metadata.deletion_timestamp.is_some() {
                                    continue;
                                }
                                let pod_data = serde_json::to_value(&pod).unwrap_or_default();
                                let msg = ServerMessage::ResourceUpdate {
                                    resource: "pods".to_string(),
                                    action: "MODIFIED".to_string(),
                                    data: pod_data,
                                };
                                if tx.send(msg).await.is_err() {
                                    return;
                                }
                            }
                            continue;
                        }
                    };

                    if let Some(pod) = pod_opt {
                        let pod_data = serde_json::to_value(&pod).unwrap_or_default();

                        // Log deletions for debugging
                        if action == "DELETED" {
                            if let Some(metadata) = pod_data.get("metadata") {
                                let name = metadata.get("name").and_then(|v| v.as_str()).unwrap_or("unknown");
                                let namespace = metadata.get("namespace").and_then(|v| v.as_str()).unwrap_or("unknown");
                                info!("Sending DELETED event for pod: {}/{}", namespace, name);
                            }
                        }

                        let msg = ServerMessage::ResourceUpdate {
                            resource: "pods".to_string(),
                            action: action.to_string(),
                            data: pod_data,
                        };

                        if tx.send(msg).await.is_err() {
                            return;
                        }
                    }
                }
                Err(e) => {
                    if is_forbidden_or_missing_watch_api(&e) {
                        warn!("Stopping pod watch due to unavailable/forbidden API: {}", e);
                        return;
                    }
                    error!("Watch error: {}", e);
                    last_watch_error = e.to_string();
                    let msg = ServerMessage::Error {
                        message: format!("Watch error: {}", e),
                    };
                    let _ = tx.send(msg).await;
                    break;
                }
            }
        }

        retry_attempt = retry_attempt.saturating_add(1);
        let backoff_secs = watch_retry_delay(&last_watch_error, retry_attempt);
        warn!(
            "pods watch stream ended; reconnecting in {}s (attempt {})",
            backoff_secs,
            retry_attempt
        );
        tokio::time::sleep(std::time::Duration::from_secs(backoff_secs as u64)).await;
    }
}

async fn watch_nodes(
    state: AppState,
    tx: tokio::sync::mpsc::Sender<ServerMessage>,
) {
    use kube::api::{DynamicObject, ListParams};

    if let Some(message) = placeholder_error_message(&state).await {
        let _ = tx.send(ServerMessage::Error { message }).await;
        return;
    }

    let client = state.kube_client().await;
    let node_resource = ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk("", "v1", "Node"), "nodes");
    let api: Api<DynamicObject> = Api::all_with(client, &node_resource);

    info!("Fetching initial node list...");
    match api.list(&ListParams::default()).await {
        Ok(list) => {
            let active_nodes: Vec<_> = list
                .items
                .into_iter()
                .filter(|node| node.metadata.deletion_timestamp.is_none())
                .collect();

            for node in active_nodes {
                let item_data = serde_json::to_value(&node).unwrap_or_default();
                let msg = ServerMessage::ResourceUpdate {
                    resource: "nodes".to_string(),
                    action: "ADDED".to_string(),
                    data: item_data,
                };

                if tx.send(msg).await.is_err() {
                    return;
                }
            }
        }
        Err(e) => {
            if is_forbidden_or_missing_api(&e) {
                warn!("Skipping nodes watch initialization due to unavailable/forbidden API: {}", e);
                return;
            }
            error!("Failed to fetch initial nodes list: {}", e);
            let msg = ServerMessage::Error {
                message: format!("Failed to fetch initial nodes: {}", e),
            };
            let _ = tx.send(msg).await;
            return;
        }
    }

    let mut retry_attempt: u32 = 0;
    let mut last_watch_error = String::new();
    loop {
        info!("Starting nodes watch stream...");
        let mut stream = std::pin::Pin::from(Box::new(watcher(api.clone(), Default::default())));

        while let Some(result) = stream.next().await {
            match result {
                Ok(event) => {
                    retry_attempt = 0;
                    use kube::runtime::watcher::Event;

                    let (action, node_opt) = match event {
                        Event::Applied(node) => {
                            // Treat deleting nodes as deleted so UI removes immediately.
                            let action = if node.metadata.deletion_timestamp.is_some() {
                                "DELETED"
                            } else {
                                "MODIFIED"
                            };
                            (action, Some(node))
                        }
                        Event::Deleted(node) => ("DELETED", Some(node)),
                        Event::Restarted(nodes) => {
                            for node in nodes {
                                if node.metadata.deletion_timestamp.is_some() {
                                    continue;
                                }
                                let item_data = serde_json::to_value(&node).unwrap_or_default();
                                let msg = ServerMessage::ResourceUpdate {
                                    resource: "nodes".to_string(),
                                    action: "MODIFIED".to_string(),
                                    data: item_data,
                                };
                                if tx.send(msg).await.is_err() {
                                    return;
                                }
                            }
                            continue;
                        }
                    };

                    if let Some(node) = node_opt {
                        let item_data = serde_json::to_value(&node).unwrap_or_default();
                        let msg = ServerMessage::ResourceUpdate {
                            resource: "nodes".to_string(),
                            action: action.to_string(),
                            data: item_data,
                        };

                        if tx.send(msg).await.is_err() {
                            return;
                        }
                    }
                }
                Err(e) => {
                    if is_forbidden_or_missing_watch_api(&e) {
                        warn!("Stopping nodes watch due to unavailable/forbidden API: {}", e);
                        return;
                    }
                    error!("Watch error for nodes: {}", e);
                    last_watch_error = e.to_string();
                    let msg = ServerMessage::Error {
                        message: format!("Watch error: {}", e),
                    };
                    let _ = tx.send(msg).await;
                    break;
                }
            }
        }

        retry_attempt = retry_attempt.saturating_add(1);
        let backoff_secs = watch_retry_delay(&last_watch_error, retry_attempt);
        warn!(
            "nodes watch stream ended; reconnecting in {}s (attempt {})",
            backoff_secs,
            retry_attempt
        );
        tokio::time::sleep(std::time::Duration::from_secs(backoff_secs as u64)).await;
    }
}

// Generic macro to create watch functions for any K8s resource type
async fn watch_helmreleases(
    state: AppState,
    tx: tokio::sync::mpsc::Sender<ServerMessage>,
) {
    use k8s_openapi::api::core::v1::Secret;
    use kube::runtime::watcher::Event;

    if let Some(message) = placeholder_error_message(&state).await {
        let _ = tx.send(ServerMessage::Error { message }).await;
        return;
    }

    let client = state.kube_client().await;
    let api: Api<Secret> = Api::all(client);
    let list_params = ListParams::default().labels("owner=helm");
    let watch_config = watcher::Config::default().labels("owner=helm");
    let mut aggregator = HelmReleaseAggregator::new();

    info!("Fetching initial helm releases list...");
    match api.list(&list_params).await {
        Ok(list) => {
            let releases = aggregator.load_initial(list.items);
            info!("Sending {} helm releases", releases.len());
            for item in releases {
                let item_data = serde_json::to_value(&item).unwrap_or_default();
                let msg = ServerMessage::ResourceUpdate {
                    resource: "helmreleases".to_string(),
                    action: "ADDED".to_string(),
                    data: item_data,
                };
                if tx.send(msg).await.is_err() {
                    return;
                }
            }
        }
        Err(e) => {
            if is_forbidden_or_missing_api(&e) {
                warn!("Skipping helm releases watch initialization due to unavailable/forbidden API: {}", e);
                return;
            }
            error!("Failed to fetch initial helm releases list: {}", e);
            let msg = ServerMessage::Error {
                message: format!("Failed to fetch initial helm releases: {}", e),
            };
            let _ = tx.send(msg).await;
            return;
        }
    }

    let mut retry_attempt: u32 = 0;
    loop {
        info!("Starting helmreleases watch stream...");
        let mut stream = std::pin::Pin::from(Box::new(watcher(api.clone(), watch_config.clone())));

        while let Some(result) = stream.next().await {
            match result {
                Ok(event) => {
                    retry_attempt = 0;
                    match event {
                        Event::Applied(secret) => {
                            if let Some((_key, release)) = aggregator.ingest_secret(&secret) {
                                let item_data = serde_json::to_value(&release).unwrap_or_default();
                                let msg = ServerMessage::ResourceUpdate {
                                    resource: "helmreleases".to_string(),
                                    action: "MODIFIED".to_string(),
                                    data: item_data,
                                };
                                if tx.send(msg).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Event::Deleted(secret) => {
                            if let Some((_key, release)) = aggregator.remove_secret(&secret) {
                                if let Some(release) = release {
                                    let item_data = serde_json::to_value(&release).unwrap_or_default();
                                    let msg = ServerMessage::ResourceUpdate {
                                        resource: "helmreleases".to_string(),
                                        action: "MODIFIED".to_string(),
                                        data: item_data,
                                    };
                                    if tx.send(msg).await.is_err() {
                                        return;
                                    }
                                } else if let Some(item) =
                                    crate::handlers::helm::helm_release_item_from_secret(&secret)
                                {
                                    let item_data = serde_json::json!({
                                        "name": item.name,
                                        "namespace": item.namespace,
                                    });
                                    let msg = ServerMessage::ResourceUpdate {
                                        resource: "helmreleases".to_string(),
                                        action: "DELETED".to_string(),
                                        data: item_data,
                                    };
                                    if tx.send(msg).await.is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                        Event::Restarted(secrets) => {
                            let releases = aggregator.load_initial(secrets);
                            for item in releases {
                                let item_data = serde_json::to_value(&item).unwrap_or_default();
                                let msg = ServerMessage::ResourceUpdate {
                                    resource: "helmreleases".to_string(),
                                    action: "MODIFIED".to_string(),
                                    data: item_data,
                                };
                                if tx.send(msg).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    if is_forbidden_or_missing_watch_api(&e) {
                        warn!("Stopping helm releases watch due to unavailable/forbidden API: {}", e);
                        return;
                    }
                    error!("Watch error for helmreleases: {}", e);
                    let msg = ServerMessage::Error {
                        message: format!("Watch error: {}", e),
                    };
                    let _ = tx.send(msg).await;
                    break;
                }
            }
        }

        retry_attempt = retry_attempt.saturating_add(1);
        let backoff_secs = std::cmp::min(10, retry_attempt);
        warn!(
            "helmreleases watch stream ended; reconnecting in {}s (attempt {})",
            backoff_secs,
            retry_attempt
        );
        tokio::time::sleep(std::time::Duration::from_secs(backoff_secs as u64)).await;
    }
}

macro_rules! create_watch_fn {
    ($fn_name:ident, $resource_type:ty, $resource_name:expr) => {
        async fn $fn_name(
            state: AppState,
            tx: tokio::sync::mpsc::Sender<ServerMessage>,
        ) {
            use kube::api::ListParams;

            if let Some(message) = placeholder_error_message(&state).await {
                let _ = tx.send(ServerMessage::Error { message }).await;
                return;
            }

            let client = state.kube_client().await;

            let api: Api<$resource_type> = Api::all(client);
            
            // First, send all existing resources
            info!("Fetching initial {} list...", $resource_name);
            match api.list(&ListParams::default()).await {
                Ok(list) => {
                    let total_items = list.items.len();
                    
                    info!("Sending {} {}", total_items, $resource_name);
                    
                    for item in list.items {
                        let item_data = serde_json::to_value(&item).unwrap_or_default();
                        
                        let msg = ServerMessage::ResourceUpdate {
                            resource: $resource_name.to_string(),
                            action: "ADDED".to_string(),
                            data: item_data,
                        };

                        if tx.send(msg).await.is_err() {
                            return; // Client disconnected
                        }
                    }
                }
                Err(e) => {
                    if is_forbidden_or_missing_api(&e) {
                        warn!("Skipping {} watch initialization due to unavailable/forbidden API: {}", $resource_name, e);
                        return;
                    }
                    error!("Failed to fetch initial {} list: {}", $resource_name, e);
                    let msg = ServerMessage::Error {
                        message: format!("Failed to fetch initial {}: {}", $resource_name, e),
                    };
                    let _ = tx.send(msg).await;
                    return;
                }
            }

            // Now watch for changes. If the watch stream drops due to transient network
            // issues, restart it so realtime updates keep flowing without page refresh.
            let mut retry_attempt: u32 = 0;
            let mut last_watch_error = String::new();
            loop {
                info!("Starting {} watch stream...", $resource_name);
                let mut stream = std::pin::Pin::from(Box::new(watcher(api.clone(), Default::default())));

                while let Some(result) = stream.next().await {
                    match result {
                        Ok(event) => {
                            retry_attempt = 0;
                            use kube::runtime::watcher::Event;

                            let (action, item_opt) = match event {
                                Event::Applied(item) => ("MODIFIED", Some(item)),
                                Event::Deleted(item) => ("DELETED", Some(item)),
                                Event::Restarted(items) => {
                                    for item in items {
                                        let item_data = serde_json::to_value(&item).unwrap_or_default();
                                        let msg = ServerMessage::ResourceUpdate {
                                            resource: $resource_name.to_string(),
                                            action: "MODIFIED".to_string(),
                                            data: item_data,
                                        };
                                        if tx.send(msg).await.is_err() {
                                            return;
                                        }
                                    }
                                    continue;
                                }
                            };

                            if let Some(item) = item_opt {
                                let item_data = serde_json::to_value(&item).unwrap_or_default();

                                let msg = ServerMessage::ResourceUpdate {
                                    resource: $resource_name.to_string(),
                                    action: action.to_string(),
                                    data: item_data,
                                };

                                if tx.send(msg).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Err(e) => {
                            if is_forbidden_or_missing_watch_api(&e) {
                                warn!("Stopping {} watch due to unavailable/forbidden API: {}", $resource_name, e);
                                return;
                            }
                            error!("Watch error for {}: {}", $resource_name, e);
                            last_watch_error = e.to_string();
                            let msg = ServerMessage::Error {
                                message: format!("Watch error: {}", e),
                            };
                            let _ = tx.send(msg).await;
                            break;
                        }
                    }
                }

                retry_attempt = retry_attempt.saturating_add(1);
                let backoff_secs = watch_retry_delay(&last_watch_error, retry_attempt);
                warn!(
                    "{} watch stream ended; reconnecting in {}s (attempt {})",
                    $resource_name,
                    backoff_secs,
                    retry_attempt
                );
                tokio::time::sleep(std::time::Duration::from_secs(backoff_secs as u64)).await;
            }
        }
    };
}

// Create watch functions for each resource type
create_watch_fn!(watch_deployments, k8s_openapi::api::apps::v1::Deployment, "deployments");
create_watch_fn!(watch_daemonsets, k8s_openapi::api::apps::v1::DaemonSet, "daemonsets");
create_watch_fn!(watch_replicasets, k8s_openapi::api::apps::v1::ReplicaSet, "replicasets");
create_watch_fn!(watch_cronjobs, k8s_openapi::api::batch::v1::CronJob, "cronjobs");
create_watch_fn!(watch_events, k8s_openapi::api::core::v1::Event, "events");
create_watch_fn!(watch_namespaces, k8s_openapi::api::core::v1::Namespace, "namespaces");
create_watch_fn!(watch_services, k8s_openapi::api::core::v1::Service, "services");
create_watch_fn!(watch_configmaps, k8s_openapi::api::core::v1::ConfigMap, "configmaps");
create_watch_fn!(watch_secrets, k8s_openapi::api::core::v1::Secret, "secrets");
create_watch_fn!(watch_resourcequotas, k8s_openapi::api::core::v1::ResourceQuota, "resourcequotas");
create_watch_fn!(watch_limitranges, k8s_openapi::api::core::v1::LimitRange, "limitranges");
create_watch_fn!(watch_hpa, k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler, "hpa");
create_watch_fn!(watch_pdb, k8s_openapi::api::policy::v1::PodDisruptionBudget, "pdb");
create_watch_fn!(watch_ingresses, k8s_openapi::api::networking::v1::Ingress, "ingresses");
create_watch_fn!(watch_ingressclasses, k8s_openapi::api::networking::v1::IngressClass, "ingressclasses");
create_watch_fn!(watch_endpoints, k8s_openapi::api::core::v1::Endpoints, "endpoints");
create_watch_fn!(watch_networkpolicies, k8s_openapi::api::networking::v1::NetworkPolicy, "networkpolicies");
create_watch_fn!(watch_persistentvolumes, k8s_openapi::api::core::v1::PersistentVolume, "persistentvolumes");
create_watch_fn!(watch_persistentvolumeclaims, k8s_openapi::api::core::v1::PersistentVolumeClaim, "persistentvolumeclaims");
create_watch_fn!(watch_storageclasses, k8s_openapi::api::storage::v1::StorageClass, "storageclasses");
create_watch_fn!(watch_serviceaccounts, k8s_openapi::api::core::v1::ServiceAccount, "serviceaccounts");
create_watch_fn!(watch_clusterroles, k8s_openapi::api::rbac::v1::ClusterRole, "clusterroles");
create_watch_fn!(watch_clusterrolebindings, k8s_openapi::api::rbac::v1::ClusterRoleBinding, "clusterrolebindings");
create_watch_fn!(watch_roles, k8s_openapi::api::rbac::v1::Role, "roles");
create_watch_fn!(watch_rolebindings, k8s_openapi::api::rbac::v1::RoleBinding, "rolebindings");
create_watch_fn!(watch_priorityclasses, k8s_openapi::api::scheduling::v1::PriorityClass, "priorityclasses");
create_watch_fn!(watch_runtimeclasses, k8s_openapi::api::node::v1::RuntimeClass, "runtimeclasses");
create_watch_fn!(watch_leases, k8s_openapi::api::coordination::v1::Lease, "leases");
create_watch_fn!(watch_crds, k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition, "crds");

fn mwc_api_resource() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("admissionregistration.k8s.io", "v1", "MutatingWebhookConfiguration"),
        "mutatingwebhookconfigurations",
    )
}

fn vwc_api_resource() -> ApiResource {
    ApiResource::from_gvk_with_plural(
        &GroupVersionKind::gvk("admissionregistration.k8s.io", "v1", "ValidatingWebhookConfiguration"),
        "validatingwebhookconfigurations",
    )
}

async fn watch_dynamic_cluster_resource(
    state: AppState,
    tx: tokio::sync::mpsc::Sender<ServerMessage>,
    ar: ApiResource,
    resource_name: &str,
) {
    if let Some(message) = placeholder_error_message(&state).await {
        let _ = tx.send(ServerMessage::Error { message }).await;
        return;
    }

    let client = state.kube_client().await;

    let api: Api<DynamicObject> = Api::all_with(client, &ar);
    info!("Fetching initial {} list...", resource_name);
    match api.list(&ListParams::default()).await {
        Ok(list) => {
            for item in list.items {
                let item_data = serde_json::to_value(custom_resource_from_dynamic(item)).unwrap_or_default();
                if tx.send(ServerMessage::ResourceUpdate {
                    resource: resource_name.to_string(),
                    action: "ADDED".to_string(),
                    data: item_data,
                })
                .await
                .is_err()
                {
                    return;
                }
            }
        }
        Err(e) => {
            if is_forbidden_or_missing_api(&e) {
                warn!("Skipping {} watch initialization due to unavailable/forbidden API: {}", resource_name, e);
                return;
            }
            error!("Failed to fetch initial {} list: {}", resource_name, e);
            let _ = tx.send(ServerMessage::Error {
                message: format!("Failed to fetch initial {}: {}", resource_name, e),
            })
            .await;
            return;
        }
    }
    info!("Starting {} watch stream...", resource_name);
    let stream = watcher(api, Default::default());
    tokio::pin!(stream);
    while let Some(result) = stream.next().await {
        match result {
            Ok(event) => {
                use kube::runtime::watcher::Event;
                let (action, item_opt) = match event {
                    Event::Applied(item) => ("MODIFIED", Some(item)),
                    Event::Deleted(item) => ("DELETED", Some(item)),
                    Event::Restarted(items) => {
                        for item in items {
                            let item_data = serde_json::to_value(custom_resource_from_dynamic(item)).unwrap_or_default();
                            if tx.send(ServerMessage::ResourceUpdate {
                                resource: resource_name.to_string(),
                                action: "MODIFIED".to_string(),
                                data: item_data,
                            })
                            .await
                            .is_err()
                            {
                                return;
                            }
                        }
                        continue;
                    }
                };
                if let Some(item) = item_opt {
                    let item_data = serde_json::to_value(custom_resource_from_dynamic(item)).unwrap_or_default();
                    if tx.send(ServerMessage::ResourceUpdate {
                        resource: resource_name.to_string(),
                        action: action.to_string(),
                        data: item_data,
                    })
                    .await
                    .is_err()
                    {
                        return;
                    }
                }
            }
            Err(e) => {
                if is_forbidden_or_missing_watch_api(&e) {
                    warn!("Stopping {} watch due to unavailable/forbidden API: {}", resource_name, e);
                    return;
                }
                error!("Watch error for {}: {}", resource_name, e);
                let _ = tx.send(ServerMessage::Error {
                    message: format!("Watch error: {}", e),
                })
                .await;
                return;
            }
        }
    }
}

async fn watch_mwcs(state: AppState, tx: tokio::sync::mpsc::Sender<ServerMessage>) {
    watch_dynamic_cluster_resource(state, tx, mwc_api_resource(), "mwc").await;
}

async fn watch_vwcs(state: AppState, tx: tokio::sync::mpsc::Sender<ServerMessage>) {
    watch_dynamic_cluster_resource(state, tx, vwc_api_resource(), "vwc").await;
}

async fn watch_custom_resources(
    state: AppState,
    tx: tokio::sync::mpsc::Sender<ServerMessage>,
    resource_name: &str,
    crd_name: &str,
) {
    if let Some(message) = placeholder_error_message(&state).await {
        let _ = tx.send(ServerMessage::Error { message }).await;
        return;
    }

    let client = state.kube_client().await;

    let crd_api: Api<CustomResourceDefinition> = Api::all(client.clone());
    let crd = match crd_api.get(crd_name).await {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to fetch CRD {}: {}", crd_name, e);
            let _ = tx.send(ServerMessage::Error { message: format!("CRD not found: {}", crd_name) }).await;
            return;
        }
    };
    let spec = &crd.spec;
    let names = &spec.names;
    let storage_version = spec
        .versions
        .iter()
        .find(|v| v.storage)
        .or_else(|| spec.versions.first())
        .map(|v| v.name.clone())
        .unwrap_or_default();
    let gvk = GroupVersionKind::gvk(&spec.group, &storage_version, &names.kind);
    let ar = ApiResource::from_gvk_with_plural(&gvk, &names.plural);

    let api: Api<DynamicObject> = Api::all_with(client.clone(), &ar);

    let enrich_gateways = crate::handlers::crd::is_gateway_api_gateway(&spec.group, &names.kind);

    info!("Fetching initial custom resource list for {}...", resource_name);
    match list_custom_resources_for_crd(client.clone(), crd_name, None).await {
        Ok(items) => {
            for item in items {
                let item_data = serde_json::to_value(&item).unwrap_or_default();
                if tx
                    .send(ServerMessage::ResourceUpdate {
                        resource: resource_name.to_string(),
                        action: "ADDED".to_string(),
                        data: item_data,
                    })
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
        Err(e) => {
            if is_forbidden_or_missing_api(&e) {
                warn!(
                    "Skipping custom resource watch initialization for {} due to unavailable/forbidden API: {}",
                    crd_name, e
                );
                return;
            }
            error!("Failed to list custom resources for {}: {}", crd_name, e);
            let _ = tx
                .send(ServerMessage::Error {
                    message: format!("List failed: {}", e),
                })
                .await;
            return;
        }
    }

    let mut retry_attempt: u32 = 0;
    loop {
        info!("Starting custom resource watch stream for {}", resource_name);
        let mut stream = std::pin::Pin::from(Box::new(watcher(api.clone(), Default::default())));

        while let Some(result) = stream.next().await {
            match result {
                Ok(event) => {
                    retry_attempt = 0;
                    use kube::runtime::watcher::Event;
                    let (action, item_opt) = match event {
                        Event::Applied(item) => ("MODIFIED", Some(item)),
                        Event::Deleted(item) => ("DELETED", Some(item)),
                        Event::Restarted(items) => {
                            for item in items {
                                let cr_item = custom_resource_from_dynamic(item);
                                let cr_item = if enrich_gateways {
                                    crate::handlers::crd::finalize_custom_resource_item(
                                        client.clone(),
                                        &spec.group,
                                        &names.kind,
                                        cr_item,
                                    )
                                    .await
                                } else {
                                    cr_item
                                };
                                let item_data = serde_json::to_value(&cr_item).unwrap_or_default();
                                if tx
                                    .send(ServerMessage::ResourceUpdate {
                                        resource: resource_name.to_string(),
                                        action: "MODIFIED".to_string(),
                                        data: item_data,
                                    })
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            continue;
                        }
                    };
                    if let Some(item) = item_opt {
                        let cr_item = custom_resource_from_dynamic(item);
                        let cr_item = if enrich_gateways {
                            crate::handlers::crd::finalize_custom_resource_item(
                                client.clone(),
                                &spec.group,
                                &names.kind,
                                cr_item,
                            )
                            .await
                        } else {
                            cr_item
                        };
                        let item_data = serde_json::to_value(&cr_item).unwrap_or_default();
                        if tx
                            .send(ServerMessage::ResourceUpdate {
                                resource: resource_name.to_string(),
                                action: action.to_string(),
                                data: item_data,
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                Err(e) => {
                    if is_forbidden_or_missing_watch_api(&e) {
                        warn!(
                            "Stopping custom resource watch for {} due to unavailable/forbidden API: {}",
                            resource_name, e
                        );
                        return;
                    }
                    error!("Watch error for {}: {}", resource_name, e);
                    let _ = tx
                        .send(ServerMessage::Error {
                            message: format!("Watch error: {}", e),
                        })
                        .await;
                    break;
                }
            }
        }

        retry_attempt = retry_attempt.saturating_add(1);
        let backoff_secs = std::cmp::min(10, retry_attempt);
        warn!(
            "Custom resource watch stream for {} ended; reconnecting in {}s (attempt {})",
            resource_name, backoff_secs, retry_attempt
        );
        tokio::time::sleep(std::time::Duration::from_secs(backoff_secs as u64)).await;
    }
}

async fn watch_dynamic_api(
    tx: tokio::sync::mpsc::Sender<ServerMessage>,
    resource_name: &str,
    api: Api<DynamicObject>,
) {
    use kube::api::ListParams;

    info!("Fetching initial {} list...", resource_name);
    match api.list(&ListParams::default()).await {
        Ok(list) => {
            for item in list.items {
                let item_data = serde_json::to_value(&item).unwrap_or_default();
                if tx.send(ServerMessage::ResourceUpdate {
                    resource: resource_name.to_string(),
                    action: "ADDED".to_string(),
                    data: item_data,
                }).await.is_err() {
                    return;
                }
            }
        }
        Err(err) => {
            if is_forbidden_or_missing_api(&err) {
                warn!("Skipping {} watch; API is unavailable: {}", resource_name, err);
                return;
            }
            error!("Failed to fetch initial {} list: {}", resource_name, err);
            let _ = tx.send(ServerMessage::Error {
                message: format!("Failed to fetch initial {resource_name}: {err}"),
            }).await;
            return;
        }
    }

    let mut retry_attempt: u32 = 0;
    let mut last_watch_error = String::new();
    loop {
        info!("Starting {} watch stream...", resource_name);
        let mut stream = std::pin::Pin::from(Box::new(watcher(api.clone(), Default::default())));
        while let Some(result) = stream.next().await {
            match result {
                Ok(event) => {
                    retry_attempt = 0;
                    use kube::runtime::watcher::Event;
                    let (action, item_opt) = match event {
                        Event::Applied(item) => ("MODIFIED", Some(item)),
                        Event::Deleted(item) => ("DELETED", Some(item)),
                        Event::Restarted(items) => {
                            for item in items {
                                let item_data = serde_json::to_value(&item).unwrap_or_default();
                                if tx.send(ServerMessage::ResourceUpdate {
                                    resource: resource_name.to_string(),
                                    action: "MODIFIED".to_string(),
                                    data: item_data,
                                }).await.is_err() {
                                    return;
                                }
                            }
                            continue;
                        }
                    };
                    if let Some(item) = item_opt {
                        let item_data = serde_json::to_value(&item).unwrap_or_default();
                        if tx.send(ServerMessage::ResourceUpdate {
                            resource: resource_name.to_string(),
                            action: action.to_string(),
                            data: item_data,
                        }).await.is_err() {
                            return;
                        }
                    }
                }
                Err(err) => {
                    if is_forbidden_or_missing_watch_api(&err) {
                        warn!("Stopping {} watch; API is unavailable: {}", resource_name, err);
                        return;
                    }
                    error!("Watch error for {}: {}", resource_name, err);
                    last_watch_error = err.to_string();
                    let _ = tx.send(ServerMessage::Error {
                        message: format!("Watch error: {err}"),
                    }).await;
                    break;
                }
            }
        }

        retry_attempt = retry_attempt.saturating_add(1);
        let backoff_secs = watch_retry_delay(&last_watch_error, retry_attempt);
        warn!(
            "{} watch stream ended; reconnecting in {}s (attempt {})",
            resource_name, backoff_secs, retry_attempt
        );
        tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
    }
}

async fn watch_fixed_dynamic(
    state: AppState,
    tx: tokio::sync::mpsc::Sender<ServerMessage>,
    group: &str,
    version: &str,
    kind: &str,
    plural: &str,
    resource_name: &str,
) {
    if let Some(message) = placeholder_error_message(&state).await {
        let _ = tx.send(ServerMessage::Error { message }).await;
        return;
    }
    let client = state.kube_client().await;
    let resource = ApiResource::from_gvk_with_plural(&GroupVersionKind::gvk(group, version, kind), plural);
    let api: Api<DynamicObject> = Api::all_with(client, &resource);
    watch_dynamic_api(tx, resource_name, api).await;
}

async fn watch_k8s137_resource(
    state: AppState,
    tx: tokio::sync::mpsc::Sender<ServerMessage>,
    resource_name: &str,
) {
    if let Some(message) = placeholder_error_message(&state).await {
        let _ = tx.send(ServerMessage::Error { message }).await;
        return;
    }
    let client = state.kube_client().await;
    let Some(api) = crate::handlers::k8s137::open_k8s137_all(client, resource_name).await else {
        info!("{resource_name} is not available on this cluster");
        return;
    };
    watch_dynamic_api(tx, resource_name, api).await;
}

#[cfg(test)]
mod exec_output_log_tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn append_exec_output_log_handles_multibyte_utf8_without_panic() {
        let log = Mutex::new(String::new());
        let chunk = "🚀".repeat(3000);
        append_exec_output_log(&log, &chunk);
        let stored = log.lock().expect("log lock");
        assert!(!stored.is_empty());
        assert!(stored.chars().count() <= 4096);
    }

    #[test]
    fn summarize_exec_output_truncates_on_char_boundaries() {
        let output = "é".repeat(600);
        let summary = summarize_exec_output(&output);
        assert!(summary.ends_with("..."));
        assert!(summary.chars().count() <= 503);
    }
}
