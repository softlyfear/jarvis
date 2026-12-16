// Fork additions: assistant.toml settings (OpenRouter and Polza keys, free-only mode, speech recognition, answer voice),
// voice server status and the command list grouped by pack.

use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use jarvis_core::assistant_config::{self, EditableSettings};
use jarvis_core::commands;
use serde::Serialize;

fn config_path() -> Result<std::path::PathBuf, String> {
    assistant_config::path().ok_or_else(|| "config directory is not set".to_string())
}

#[tauri::command]
pub fn assistant_settings_read() -> Result<EditableSettings, String> {
    assistant_config::read_editable_from(&config_path()?)
}

#[tauri::command]
pub fn assistant_settings_write(settings: EditableSettings) -> Result<(), String> {
    assistant_config::write_editable_to(&config_path()?, &settings)
}

// facts about the user the LLM remembers (actions::memory), shown in the settings window
#[tauri::command]
pub fn user_memory_list() -> Vec<jarvis_core::actions::memory::Fact> {
    jarvis_core::actions::memory::facts()
}

#[tauri::command]
pub fn user_memory_forget(index: usize) -> Result<(), String> {
    jarvis_core::actions::memory::forget_at(index).map_err(|e| e.to_string())
}

// open assistant.toml in Notepad for aliases and advanced options
#[tauri::command]
pub fn open_assistant_config() -> Result<(), String> {
    let p = config_path()?;
    assistant_config::read_editable_from(&p)?; // creates the file if missing
    let program = if cfg!(windows) { "notepad.exe" } else { "xdg-open" };
    std::process::Command::new(program)
        .arg(&p)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[derive(Serialize, Default)]
pub struct VoiceServerStatus {
    pub installed: bool,
    pub running: bool,
    pub ready: bool,
    pub stt_available: bool,
    // from /health: the graphics card and what Whisper and the voice run on
    pub gpu: Option<String>,
    pub stt_engine: Option<String>,
    pub tts_device: Option<String>,
    pub tts_error: Option<String>,
}

// async + blocking pool: the health request must not freeze the window
#[tauri::command]
pub async fn voice_server_status() -> VoiceServerStatus {
    tauri::async_runtime::spawn_blocking(voice_server_status_blocking).await.unwrap_or_default()
}

fn voice_server_status_blocking() -> VoiceServerStatus {
    // same lookup as jarvis_core::voice_server::python_path (that module needs the "reqwest" feature)
    let dir = jarvis_core::APP_DIR.join("tools").join("voice-server");
    let installed = if cfg!(windows) {
        dir.join("python").join("python.exe").exists() || dir.join(".venv").join("Scripts").join("python.exe").exists()
    } else {
        dir.join("python").join("bin").join("python3").exists() || dir.join(".venv").join("bin").join("python").exists()
    };
    let addr: SocketAddr = "127.0.0.1:5055".parse().expect("valid address");
    let mut status = VoiceServerStatus {
        installed,
        running: TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok(),
        ..Default::default()
    };
    if status.running {
        let health = reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(1500))
            .build()
            .ok()
            .and_then(|c| c.get("http://127.0.0.1:5055/health").send().ok())
            .and_then(|r| r.json::<serde_json::Value>().ok());
        if let Some(h) = health {
            status.ready = h.get("ok").and_then(|v| v.as_bool()) == Some(true);
            status.stt_available = h.get("stt").and_then(|v| v.as_bool()) == Some(true);
            let field = |k: &str| h.get(k).and_then(|v| v.as_str()).map(str::to_string);
            status.gpu = field("gpu");
            status.stt_engine = field("stt_engine");
            status.tts_device = field("tts_device");
            status.tts_error = field("tts_error");
        }
        log::info!("voice server: gpu={:?} stt={:?} tts={:?}", status.gpu, status.stt_engine, status.tts_device);
    }
    status
}

#[derive(Serialize)]
pub struct CommandInfo {
    pub id: String,
    pub kind: String,
    pub phrases: Vec<String>,
}

#[derive(Serialize)]
pub struct CommandPack {
    pub pack: String,
    pub commands: Vec<CommandInfo>,
}

#[tauri::command]
pub fn get_command_packs() -> Vec<CommandPack> {
    let lang = jarvis_core::i18n::get_language();
    let mut packs: Vec<CommandPack> = commands::parse_commands()
        .unwrap_or_default()
        .iter()
        .map(|list| CommandPack {
            pack: list.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            commands: list
                .commands
                .iter()
                .map(|c| CommandInfo {
                    id: c.id.clone(),
                    kind: c.cmd_type.clone(),
                    phrases: c.get_phrases(&lang).iter().cloned().collect(),
                })
                .collect(),
        })
        .collect();
    packs.sort_by(|a, b| a.pack.cmp(&b.pack));
    packs
}

// frontend events: clicks, navigation, UI errors
#[tauri::command]
pub fn ui_log(level: String, message: String) {
    let message: String = message.chars().take(2000).collect();
    match level.as_str() {
        "error" => error!("[ui] {}", message),
        "warn" => warn!("[ui] {}", message),
        _ => info!("[ui] {}", message),
    }
}

// hide API keys before logs leave the computer
pub fn mask_secrets(text: &str) -> String {
    text.lines()
        .map(|line| {
            if let Some((name, value)) = line.split_once('=') {
                let field = name.trim().to_ascii_lowercase();
                if matches!(field.as_str(), "keys" | "token" | "password" | "access_token" | "refresh_token" | "client_secret")
                    || field.starts_with("api_key")
                {
                    if field == "keys" && value.trim_start().starts_with('[') {
                        return mask_sensitive_line(line);
                    }
                    return format!("{name}= [скрыто]");
                }
                // Preserve masking for quoted provider-specific fields (e.g. token_backup).
                if ["keys", "token", "password"].iter().any(|prefix| field.starts_with(prefix)) {
                    return mask_sensitive_line(line);
                }
            }
            mask_prefixed(line)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn masked(key: &str) -> String {
    if key.chars().count() <= 8 { return "[скрыто]".into(); }
    let tail: String = key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    let head: String = key.chars().take(4).collect();
    format!("{}…{}", head, tail)
}

// keys = ["..."] or keys = ['...']: every quoted string, whatever format a key uses this year.
// Unquoted spans still go through the prefix scanner, so a bare sk-/AIza/eyJ/AQ. value is not skipped
// just because the line looks like a settings assignment.
fn mask_sensitive_line(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut unquoted = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '"' || chars[i] == '\'' {
            out.push_str(&mask_prefixed(&unquoted));
            unquoted.clear();
            let quote = chars[i];
            out.push(quote);
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != quote {
                i += 1;
            }
            let inner: String = chars[start..i].iter().collect();
            if !inner.is_empty() {
                out.push_str(&masked(&inner));
            }
            if i < chars.len() {
                out.push(quote);
                i += 1;
            }
        } else {
            unquoted.push(chars[i]);
            i += 1;
        }
    }
    out.push_str(&mask_prefixed(&unquoted));
    out
}

// keys elsewhere (logs): a retired Kilo JWT "eyJ...", OpenRouter/Polza "sk-..." (any token long enough
// to be a key), and Google's "AIza..." / "AQ." from logs of older versions
fn mask_prefixed(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let rest: String = chars[i..chars.len().min(i + 4)].iter().collect();
        let word_start = i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || matches!(chars[i - 1], '_' | '-'));
        let sk = rest.starts_with("sk-") && word_start;
        if rest.starts_with("AIza") || rest.starts_with("AQ.") || rest.starts_with("eyJ") || sk {
            let mut j = i;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-' | '.')) {
                j += 1;
            }
            let key: String = chars[i..j].iter().collect();
            // "sk-" alone is too common a start ("sk-ru" locale) to hide short words
            if sk && key.chars().count() < 16 {
                out.push_str(&key);
            } else {
                out.push_str(&masked(&key));
            }
            i = j;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

// Include the recent tool arguments/results (e.g. add_note), never arbitrary JSON files.
fn stage_logs(config_dir: &std::path::Path, staging: &std::path::Path) -> Result<usize, String> {
    let mut redactor = jarvis_core::secrets::SecretRedactor::default();
    // Export the exact snapshot used for redaction, even if settings change during collection.
    let mut configs = Vec::new();
    for name in ["assistant.toml", "app.db"] {
        if let Ok(mut text) = std::fs::read_to_string(config_dir.join(name)) {
            if redactor.add_config(&text).is_err() {
                text = "Некорректный файл настроек: содержимое скрыто для защиты ключей.".into();
            }
            configs.push((name, text));
        }
    }

    let mut copied = configs.len();
    for (name, text) in configs {
        std::fs::write(staging.join(name), mask_secrets(&redactor.redact(&text))).map_err(|e| e.to_string())?;
    }
    if let Ok(entries) = std::fs::read_dir(config_dir) {
        for e in entries.flatten() {
            let p = e.path();
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let wanted = name.ends_with(".txt") || name.ends_with(".log") || name == "llm-history.json";
            if !p.is_file() || !wanted {
                continue;
            }
            match std::fs::read(&p) {
                Ok(bytes) => {
                    let text = mask_secrets(&redactor.redact(&String::from_utf8_lossy(&bytes)));
                    std::fs::write(staging.join(&name), text).map_err(|e| e.to_string())?;
                    copied += 1;
                }
                Err(e) => warn!("collect_logs: {}: {}", name, e),
            }
        }
    }

    Ok(copied)
}

// All logs, recent conversation and settings (keys masked) into one zip on the Desktop.
#[tauri::command]
pub fn collect_logs(app: tauri::AppHandle) -> Result<String, String> {
    use tauri::Manager;
    let config_dir = jarvis_core::APP_CONFIG_DIR.get().ok_or("config directory is not set")?.clone();
    let stamp = chrono_like_stamp();
    let staging_dir = tempfile::Builder::new().prefix("jarvis-logs-").tempdir().map_err(|e| e.to_string())?;
    let staging = staging_dir.path();
    let copied = stage_logs(&config_dir, staging)?;
    info!("collect_logs: {} file(s) from {}", copied, config_dir.display());

    let desktop = log_destination(app.path().desktop_dir().ok());
    let zip = desktop.join(format!("jarvis-logs-{}.zip", stamp));

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Compress-Archive -Path \"$env:JARVIS_SRC\\*\" -DestinationPath $env:JARVIS_DST -Force"])
            .env("JARVIS_SRC", &staging)
            .env("JARVIS_DST", &zip)
            .creation_flags(0x0800_0000)
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("Compress-Archive failed: {:?}", status.code()));
        }
        Ok(zip.to_string_lossy().to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = zip;
        Ok(staging_dir.keep().to_string_lossy().to_string())
    }
}

// The shell's Desktop (FOLDERID_Desktop): OneDrive backup moves it out of %USERPROFILE%\Desktop,
// and Compress-Archive cannot create a zip in a folder that does not exist.
fn log_destination(desktop: Option<std::path::PathBuf>) -> std::path::PathBuf {
    desktop
        .into_iter()
        .chain(std::env::var("USERPROFILE").ok().map(|h| std::path::PathBuf::from(h).join("Desktop")))
        .find(|d| d.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

fn chrono_like_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}", secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_history_keeps_note_details_and_redacts_configured_keys() {
        let config = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        let key = "unusual-provider-token-123456789";
        std::fs::write(config.path().join("assistant.toml"), format!("[[llm.providers]]\nkeys = [\"{}\"]", key)).unwrap();
        let history = serde_json::json!({"messages": [
            {"role": "assistant", "tool_calls": [{"function": {"name": "add_note", "arguments": "{\"text\":\"Улучшить голос\"}"}}]},
            {"role": "tool", "content": format!("Записал. {}", key)}
        ]});
        std::fs::write(config.path().join("llm-history.json"), history.to_string()).unwrap();
        std::fs::write(config.path().join("private.json"), "other user data").unwrap();
        assert_eq!(stage_logs(config.path(), staging.path()).unwrap(), 2);
        let exported = std::fs::read_to_string(staging.path().join("llm-history.json")).unwrap();
        assert!(exported.contains("add_note") && exported.contains("Улучшить голос"));
        assert!(!exported.contains(key));
        assert!(serde_json::from_str::<serde_json::Value>(&exported).is_ok());
        assert!(!staging.path().join("private.json").exists());
    }

    #[test]
    fn logs_go_to_an_existing_desktop() {
        let desktop = tempfile::tempdir().unwrap();
        assert_eq!(log_destination(Some(desktop.path().to_path_buf())), desktop.path());
        let missing = desktop.path().join("OneDrive").join("Desktop");
        assert!(log_destination(Some(missing)).is_dir());
    }

    #[test]
    fn unreadable_settings_are_not_exported_as_lossy_text() {
        let config = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        std::fs::write(config.path().join("assistant.toml"), b"\xffpassword = private").unwrap();
        std::fs::write(config.path().join("app.db"), "invalid private data").unwrap();
        assert_eq!(stage_logs(config.path(), staging.path()).unwrap(), 1);
        assert!(!staging.path().join("assistant.toml").exists());
        assert!(!std::fs::read_to_string(staging.path().join("app.db")).unwrap().contains("private"));
    }

    #[test]
    fn keys_are_masked() {
        assert_eq!(mask_secrets("PASSWORD = arbitrary value"), "PASSWORD = [скрыто]");
        assert_eq!(mask_secrets("token_count = 123"), "token_count = 123");
        assert!(!mask_secrets("token_backup = 'unusual-value'").contains("unusual-value"));
        let t = "keys = [\"AIzaSyA1234567890abcdefghijk_LMNO\", \"AIzaXY\"]";
        let m = mask_secrets(t);
        assert!(!m.contains("1234567890"));
        assert!(m.contains("AIza…LMNO"));
        assert_eq!(mask_secrets("no keys here"), "no keys here");
        // the newer key format, in the config and in a log line
        let m = mask_secrets("keys = [\"AQ.Ab8RN6Jv8m9NgOO29qFpTt_secret_tail\"]\nkey AQ.Ab8RN6Jv8m9NgOO29qFpTt_secret_tail used");
        assert!(!m.contains("secret"), "{}", m);
        assert!(m.contains("AQ.A…tail"));
        assert_eq!(mask_secrets("a\nb"), "a\nb");
        let m = mask_secrets("error for eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.sig_secret_tail here");
        assert!(!m.contains("eyJzdWIi") && m.contains("here"), "{}", m);
        let m = mask_secrets("polza key sk-polza-0123456789abcdef_secret used; task-sk-short sk-ru");
        assert!(!m.contains("secret") && m.contains("sk-p…cret"), "{}", m);
        assert!(m.contains("task-sk-short sk-ru"), "{}", m);
        // TOML written with single quotes, and an unquoted value on a keys line, must not skip the prefix scan.
        let single = mask_secrets("keys = ['sk-or-v1-abcdefghijklmnopqrstuvwxyz', 'tiny']");
        assert!(!single.contains("abcdefghijklmnopqrstuvwxyz") && !single.contains("'tiny'"), "{}", single);
        assert!(single.contains("sk-o…wxyz"), "{}", single);
        let bare = mask_secrets("password = sk-or-v1-abcdefghijklmnopqrstuvwxyz");
        assert!(!bare.contains("abcdefghijklmnopqrstuvwxyz"), "{}", bare);
    }
}
