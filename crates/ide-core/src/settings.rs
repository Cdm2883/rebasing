//! User-facing settings. Layered: defaults → global `settings.toml` →
//! project `.openidea/settings.toml`. Loading/merging lives in `ide-workspace`.

use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::BTreeMap;

pub use crate::editor_settings::*;
pub use crate::inspection_settings::*;
pub use crate::proxy_settings::{ProxyKind, ProxyMode, ProxySettings};
pub use crate::remote_settings::*;
pub use crate::web_server_settings::*;
pub use crate::workflow_settings::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub general: GeneralSettings,
    pub appearance: AppearanceSettings,
    pub editor: EditorSettings,
    pub keymap: String,
    pub files: FileSettings,
    /// Per-action keybinding overrides on top of the `keymap` preset: action id →
    /// bindings (`Meta+Shift+O`, chords space-separated). An empty list unbinds.
    pub keymap_overrides: BTreeMap<String, Vec<String>>,
    /// User keymaps (Keymap › Duplicate…): id → name, parent preset and the
    /// keymap's own overrides. `keymap` may name one of these ids.
    pub custom_keymaps: BTreeMap<String, CustomKeymap>,
    pub notifications: NotificationSettings,
    /// System Settings › HTTP Proxy (global only).
    pub proxy: ProxySettings,
    /// Interpreters / toolchains per language (Python, Node.js, Rust, Go, TypeScript).
    pub languages: LanguagesSettings,
    /// Project Structure: source / test / resource / excluded folders (project-relative).
    pub project_structure: ProjectStructureSettings,
    /// Version Control (Git, Commit, Confirmation, Issue Navigation).
    pub vcs: VcsSettings,
    /// Build, Execution, Deployment › Compiler (Build tool window).
    pub build: BuildSettings,
    /// Build, Execution, Deployment › Console.
    pub console: ConsoleSettings,
    pub debugger: DebuggerSettings,
    pub run: RunSettings,
    /// Tools › Terminal.
    pub terminal: TerminalSettings,
    pub actions_on_save: ActionsOnSaveSettings,
    pub external_tools: Vec<ExternalTool>,
    /// Tools › Diff & Merge › External Diff Tools.
    pub external_diff: ExternalDiffSettings,
    /// Language servers / debug adapters at a user-chosen location, by the
    /// command the language definition launches (`elixir-ls`, `codelldb`).
    pub tools: BTreeMap<String, ToolSettings>,
    /// Per language server, by name (`rust-analyzer`): launch and protocol
    /// options on top of the language definition, or a server defined here.
    pub language_servers: BTreeMap<String, LanguageServerSettings>,
    /// Languages & Frameworks › JSON Schema Mappings: schemas for JSON and YAML files.
    pub json_schemas: Vec<JsonSchemaMapping>,
    /// Tools › Download sources: a mirror prefix for the release archives the installer fetches.
    pub tool_downloads: ToolDownloadSettings,
    /// Editor › Inspections profiles.
    pub inspections: InspectionSettings,
    /// Editor › Natural Languages › Spelling.
    pub spelling: SpellingSettings,
    /// Tools › SSH Configurations.
    pub ssh: SshSettings,
    pub remote_development: RemoteDevelopmentSettings,
    /// Build, Execution, Deployment › Deployment.
    pub deployment: DeploymentSettings,
    /// Build, Execution, Deployment › Run Targets.
    pub run_targets: Vec<RunTarget>,
    pub cmake: CMakeSettings,
    /// Build, Execution, Deployment › Toolchains; the first is the default.
    pub toolchains: Vec<Toolchain>,
    /// Settings › Agents.
    pub agents: AgentSettings,
    /// Agents › MCP Server (global only).
    pub mcp_server: McpServerSettings,
    /// Tools › Agents: Command Execution Policy.
    pub agent_security: AgentSecuritySettings,
    /// Appearance & Behavior › Scopes: named file sets other settings refer to.
    pub scopes: Vec<NamedScope>,
    /// Appearance & Behavior › File Colors.
    pub file_colors: FileColorSettings,
    /// Database › Query Execution, Languages & Frameworks › SQL Resolution Scopes.
    pub database: DatabaseSettings,
    /// Settings › Settings Sync (global only, never synced itself).
    pub settings_sync: SettingsSyncSettings,
    /// Tools › Mobile Pairing: the relay servers phones pair through.
    pub mobile: MobileSettings,
    /// Settings › Tools › Web Server (global only): the web IDE server's sign-in and listener.
    pub web_server: WebServerSettings,
    /// Plugin settings (`[contributes.settings]`): plugin id → its values by key.
    #[specta(type = BTreeMap<String, BTreeMap<String, specta_typescript::Unknown>>)]
    pub plugins: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
}

/// Settings › Agents: what the conversation shows and how messages are sent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentSettings {
    /// Context window use.
    pub show_context_usage: bool,
    /// Time the agent spent on the task.
    pub show_work_time: bool,
    /// The account's usage-limit windows (Claude's 5-hour and weekly limits).
    pub show_usage_limits: bool,
    /// What the session has cost so far, as the agent reports it.
    pub show_cost: bool,
    /// Streaming text is revealed at a steady pace rather than chunk by chunk.
    pub smooth_text: bool,
    /// Conversations and the composer expand to the full width of the pane instead of staying in a centred column.
    pub fit_window_width: bool,
    /// The prompt shows the Optimize Prompt button left of Send.
    pub optimize_prompt_button: bool,
    /// The prompt shows a microphone that starts the system's dictation (Edit › Start Dictation).
    pub dictation_button: bool,
    /// Read Aloud voice by name, as the system lists it; empty picks one for each passage's language.
    pub read_aloud_voice: String,
    #[serde(deserialize_with = "or_default")]
    #[specta(type = ReadAloudSpeed)]
    pub read_aloud_speed: ReadAloudSpeed,
    /// A reply is read aloud when its turn ends, in the task being looked at.
    pub read_replies_aloud: bool,
    /// Chat text follows the interface font (Appearance › Use custom font).
    pub chat_use_ui_font: bool,
    /// Chat text family when it does not follow the interface font.
    pub chat_font_family: String,
    /// Covers characters the chat font lacks.
    pub chat_font_fallback: String,
    pub chat_font_size: u32,
    /// Code in chat follows the built-in code font.
    pub code_use_default_font: bool,
    /// Code family when it does not follow the built-in code font.
    pub code_font_family: String,
    /// Covers characters the code font lacks.
    pub code_font_fallback: String,
    pub code_font_size: u32,
    #[serde(deserialize_with = "or_default")]
    #[specta(type = ThinkingDisplay)]
    pub thinking: ThinkingDisplay,
    #[serde(deserialize_with = "or_default")]
    #[specta(type = ToolCallDisplay)]
    pub tool_calls: ToolCallDisplay,
    /// A tool call's output (a command's, a diff) is shown without opening it.
    pub expand_tool_output: bool,
    #[serde(deserialize_with = "or_default")]
    #[specta(type = SendKey)]
    pub send_with: SendKey,
    /// What sending does while the agent works: queue the message for after the turn, or
    /// send it into the turn.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = WhileRunning)]
    pub while_running: WhileRunning,
    /// Whether new tasks start in the agent's mode that approves everything (Claude Code's
    /// bypass permissions, Codex's full access) or in one that asks. User settings only.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = NewTaskApprovals)]
    pub new_task_approvals: NewTaskApprovals,
    /// How long an in-flight turn hit by a transient network outage waits and probes for
    /// connectivity before degrading to a manual Resume prompt.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = NetworkRetryWindow)]
    pub network_retry_window: NetworkRetryWindow,
    /// What opening a project does with tasks interrupted when OpenIDEA closed or restarted.
    /// User settings only.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = ResumeInterruptedPolicy)]
    pub resume_interrupted: ResumeInterruptedPolicy,
    /// Warn before closing a local window whose project still has running agent tasks.
    /// User settings only.
    pub confirm_terminate_on_close: bool,
    /// Minutes an idle resumable agent stays alive after its turn before being stopped (at most
    /// 1440); 0 disables automatic idle release (the agent still stops on archive, window close,
    /// or quit). User settings only.
    pub idle_release_minutes: u32,
    /// Settings new tasks of an agent start with: agent id → option id → value.
    #[serde(deserialize_with = "agent_defaults")]
    #[specta(type = BTreeMap<String, BTreeMap<String, String>>)]
    pub defaults: BTreeMap<String, BTreeMap<String, String>>,
    /// MCP servers passed to coding agents in `session/new`, `session/load` and `session/fork`,
    /// keyed by server name (`[agents.mcpServers.<name>]`).
    #[serde(deserialize_with = "or_default")]
    #[specta(type = BTreeMap<String, AgentMcpServer>)]
    pub mcp_servers: BTreeMap<String, AgentMcpServer>,
    /// Custom MCP Registry base URL (`agents.mcpRegistryUrl`); empty = GitHub MCP Registry.
    pub mcp_registry_url: String,
    /// How agent skills may run, keyed by skill name (`[agents.skills.<name>]`); `SKILL.md`
    /// files on disk are never modified.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = BTreeMap<String, AgentSkillPolicy>)]
    pub skills: BTreeMap<String, AgentSkillPolicy>,
    /// Agent memory policies (`[agents.memory]`): cross-session auto-memory mode, built-in
    /// MCP memory bridge, and per-entry modes; tracked files on disk are never modified.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = AgentMemorySettings)]
    pub memory: AgentMemorySettings,
    /// Agent plugin bundle policies (`[agents.plugins]`): registered marketplaces and non-sensitive
    /// config. Enablement lives in each harness's native config; capability consent is stored per machine.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = AgentPluginSettings)]
    pub plugins: AgentPluginSettings,
    /// Scheduled agent automations and headless scheduler host policies (`[agents.automations]`).
    #[serde(deserialize_with = "or_default")]
    #[specta(type = AgentAutomationSettings)]
    pub automations: AgentAutomationSettings,
    /// Where swarm members may run and with which agents (`[agents.swarm]`).
    #[serde(deserialize_with = "or_default")]
    #[specta(type = AgentSwarmSettings)]
    pub swarm: AgentSwarmSettings,
    /// Agent execution observability, dead-weight thresholds, and opt-in OTLP export (`[agents.observability]`).
    #[serde(deserialize_with = "or_default")]
    #[specta(type = AgentObservabilitySettings)]
    pub observability: AgentObservabilitySettings,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            show_context_usage: true,
            show_work_time: true,
            show_usage_limits: true,
            show_cost: false,
            smooth_text: true,
            fit_window_width: false,
            optimize_prompt_button: true,
            dictation_button: true,
            read_aloud_voice: String::new(),
            read_aloud_speed: ReadAloudSpeed::Normal,
            read_replies_aloud: false,
            chat_use_ui_font: true,
            chat_font_family: "Inter".into(),
            chat_font_fallback: String::new(),
            chat_font_size: 13,
            code_use_default_font: true,
            code_font_family: "JetBrains Mono".into(),
            code_font_fallback: String::new(),
            code_font_size: 13,
            thinking: ThinkingDisplay::Auto,
            tool_calls: ToolCallDisplay::Grouped,
            expand_tool_output: false,
            send_with: SendKey::Enter,
            while_running: WhileRunning::Queue,
            new_task_approvals: NewTaskApprovals::Bypass,
            network_retry_window: NetworkRetryWindow::Hour1,
            resume_interrupted: ResumeInterruptedPolicy::Ask,
            confirm_terminate_on_close: true,
            idle_release_minutes: DEFAULT_AGENT_IDLE_RELEASE_MINUTES,
            defaults: BTreeMap::new(),
            mcp_servers: BTreeMap::new(),
            mcp_registry_url: String::new(),
            skills: BTreeMap::new(),
            memory: AgentMemorySettings::default(),
            plugins: AgentPluginSettings::default(),
            automations: AgentAutomationSettings::default(),
            swarm: AgentSwarmSettings::default(),
            observability: AgentObservabilitySettings::default(),
        }
    }
}

/// Default for [`AgentSettings::idle_release_minutes`]: stop idle resumable agents after 5 minutes.
pub const DEFAULT_AGENT_IDLE_RELEASE_MINUTES: u32 = 5;
/// Upper bound for [`AgentSettings::idle_release_minutes`]: 24 hours (0 disables idle release).
pub const MAX_AGENT_IDLE_RELEASE_MINUTES: u32 = 24 * 60;

/// Duration an idle resumable agent stays alive; `None` when `minutes` is 0 (idle release off).
pub fn agent_idle_release_delay(minutes: u32) -> Option<std::time::Duration> {
    (minutes > 0).then(|| std::time::Duration::from_secs(u64::from(minutes.min(MAX_AGENT_IDLE_RELEASE_MINUTES)) * 60))
}

/// Returns `true` when an HTTP header name looks like it carries credentials or secrets and must
/// not be persisted in plaintext settings files.
/// Keep in sync with `isSensitiveOtlpHeader` in `src/features/settings/model/schema.ts`.
pub fn is_sensitive_otlp_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "authorization" | "proxy-authorization" | "cookie" | "set-cookie")
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("api-key")
        || lower.contains("apikey")
        || lower.contains("credential")
}

fn non_secret_otlp_headers<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeMap<String, String>, D::Error> {
    let raw = Option::<BTreeMap<String, String>>::deserialize(d)?.unwrap_or_default();
    Ok(raw
        .into_iter()
        .filter(|(k, _)| {
            let trimmed = k.trim();
            !trimmed.is_empty() && !is_sensitive_otlp_header(trimmed)
        })
        .collect())
}

/// Settings › Agents › Observability: local ledger indexing, dead-weight reporting thresholds,
/// and opt-in OpenTelemetry (OTLP/HTTP JSON) trace export.
/// Always read from user/global settings (`~/.config/openidea/settings.toml`); project-scoped
/// `.openidea/settings.toml` overrides are ignored so repositories cannot redirect trace export.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentObservabilitySettings {
    /// Persist compact local per-task summaries for cross-task workspace analytics.
    pub enabled: bool,
    /// Minimum attached sessions with 0 invocations before an asset appears in the Dead-Weight Report.
    pub dead_weight_min_sessions: u32,
    /// Opt-in OTLP/HTTP JSON traces endpoint (e.g. `http://127.0.0.1:4318/v1/traces`); empty = local only.
    pub otlp_endpoint: String,
    /// Optional non-secret HTTP headers sent with OTLP trace export requests. Secret-bearing header
    /// names (`Authorization`, `Cookie`, `*token*`, `*secret*`, `*api-key*`, etc.) are stripped on
    /// load and refused if passed to `push_otlp_traces`.
    #[serde(deserialize_with = "non_secret_otlp_headers")]
    #[specta(type = BTreeMap<String, String>)]
    pub otlp_headers: BTreeMap<String, String>,
}

impl Default for AgentObservabilitySettings {
    fn default() -> Self {
        Self { enabled: true, dead_weight_min_sessions: 3, otlp_endpoint: String::new(), otlp_headers: BTreeMap::new() }
    }
}

/// Settings › Agents › Swarm: the machines swarm members may run on and the agents they may be.
/// What a swarm does (how many members, who reviews) is up to its coordinator, not set here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentSwarmSettings {
    /// By machine: [`SWARM_LOCAL_MACHINE`] for this computer, else an SSH configuration's id.
    /// A machine not listed uses [`SwarmMachineSettings::default_for`].
    #[serde(deserialize_with = "or_default")]
    #[specta(type = BTreeMap<String, SwarmMachineSettings>)]
    pub machines: BTreeMap<String, SwarmMachineSettings>,
    /// The model members of an agent start with, by agent id; unset follows the coordinator
    /// when it is the same agent, else the agent's own default.
    pub member_models: BTreeMap<String, String>,
    /// The thinking effort members of an agent start with, by agent id; unset leaves the
    /// agent's own default.
    pub member_efforts: BTreeMap<String, String>,
}

/// This computer's key in [`AgentSwarmSettings::machines`].
pub const SWARM_LOCAL_MACHINE: &str = "local";

/// How many members a machine runs at once when nothing is set.
pub const SWARM_DEFAULT_PARALLEL: u32 = 4;

/// One machine of Settings › Agents › Swarm.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct SwarmMachineSettings {
    /// Members may be placed here.
    pub enabled: bool,
    /// Members running here at once; more wait for a free place.
    pub parallel: u32,
    /// Agent ids that may not be members here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_agents: Vec<String>,
    /// Existing Git checkout of this project on the machine; its Git object store is
    /// borrowed via `objects/info/alternates` and its refs are excluded from push bundles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub remote_repo_path: Option<String>,
}

impl Default for SwarmMachineSettings {
    fn default() -> Self {
        Self { enabled: true, parallel: SWARM_DEFAULT_PARALLEL, excluded_agents: Vec::new(), remote_repo_path: None }
    }
}

impl SwarmMachineSettings {
    /// This computer is on unless turned off; a remote machine only once turned on.
    pub fn default_for(machine: &str) -> Self {
        Self { enabled: machine == SWARM_LOCAL_MACHINE, ..Self::default() }
    }
}

impl AgentSwarmSettings {
    pub fn machine(&self, machine: &str) -> SwarmMachineSettings {
        self.machines.get(machine).cloned().unwrap_or_else(|| SwarmMachineSettings::default_for(machine))
    }
}

/// Transport of an MCP server configured in Settings › Agents › MCP Servers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum McpTransport {
    #[default]
    Stdio,
    Http,
    Sse,
}

/// An MCP server passed to coding agents in `session/new`, `session/load` and `session/fork`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentMcpServer {
    #[serde(deserialize_with = "or_default")]
    #[specta(type = McpTransport)]
    pub transport: McpTransport,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Agent provider ids this server is enabled for (e.g. `["claude", "codex"]`);
    /// empty means enabled for all agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    /// Canonical MCP registry server identifier (e.g. `microsoft/playwright-mcp`) when installed from a registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub registry_name: Option<String>,
    /// Normalized MCP registry base URL (e.g. `https://api.mcp.github.com`) when installed from a registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub registry_url: Option<String>,
}

impl Default for AgentMcpServer {
    fn default() -> Self {
        Self {
            transport: McpTransport::Stdio,
            enabled: true,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            url: None,
            headers: BTreeMap::new(),
            agents: Vec::new(),
            registry_name: None,
            registry_url: None,
        }
    }
}

/// How an agent skill may run (`[agents.skills.<name>] mode = …`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AgentSkillMode {
    /// The model decides when to use it.
    #[default]
    Auto,
    /// Only when the user invokes it with `/name`.
    SlashOnly,
    /// Never.
    Off,
}

/// A skill's policy in Settings › Agents › Skills, stored without touching its `SKILL.md`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentSkillPolicy {
    #[serde(deserialize_with = "or_default")]
    #[specta(type = AgentSkillMode)]
    pub mode: AgentSkillMode,
}

impl Default for AgentSkillPolicy {
    fn default() -> Self {
        Self { mode: AgentSkillMode::Auto }
    }
}

/// How an agent's automatic cross-session memory runs (`[agents.memory.providers.<id>]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AutoMemoryMode {
    /// Leave the agent's own configuration untouched.
    #[default]
    Inherit,
    /// Read past memories and record new ones.
    ReadWrite,
    /// Read past memories without recording new ones.
    ReadOnly,
    /// Neither read nor record cross-session auto-memories.
    Off,
}

/// Per-provider auto-memory policy (`[agents.memory.providers.<id>]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentProviderMemoryPolicy {
    #[serde(deserialize_with = "or_default")]
    #[specta(type = AutoMemoryMode)]
    pub auto_memory: AutoMemoryMode,
}

/// Agent memory settings (`[agents.memory]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentMemorySettings {
    /// Per-provider cross-session auto-memory overrides (`[agents.memory.providers.<provider>]`).
    #[serde(deserialize_with = "or_default", skip_serializing_if = "BTreeMap::is_empty")]
    #[specta(type = BTreeMap<String, AgentProviderMemoryPolicy>)]
    pub providers: BTreeMap<String, AgentProviderMemoryPolicy>,
}

/// One agent plugin bundle's policy in Settings › Agents › Plugins
/// (`[agents.plugins.entries."<harness>:<plugin>@<marketplace>"]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentPluginEntryPolicy {
    /// Non-sensitive `userConfig` / `variables` key-value pairs; sensitive values live in OS Keychain.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub config: BTreeMap<String, String>,
}

/// Agent plugin bundle settings (`[agents.plugins]`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentPluginSettings {
    /// Registered plugin marketplaces (`owner/repo[#ref]`, GitHub URL, or local directory/manifest path).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marketplaces: Vec<String>,
    /// Per-plugin non-sensitive native option hints, keyed by `<harness>:<plugin>@<marketplace>`.
    #[serde(deserialize_with = "or_default", skip_serializing_if = "BTreeMap::is_empty")]
    #[specta(type = BTreeMap<String, AgentPluginEntryPolicy>)]
    pub entries: BTreeMap<String, AgentPluginEntryPolicy>,
}

/// When OpenIDEA holds an OS idle-sleep assertion during active automation turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AutomationPreventSleep {
    /// Prevent idle sleep while plugged into AC power.
    #[default]
    Ac,
    /// Prevent idle sleep whenever an automated turn is running.
    Always,
    /// Never hold an idle-sleep assertion.
    Never,
}

/// What the scheduler does when one or more scheduled occurrences fell due while asleep or offline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum AutomationMisfirePolicy {
    /// Coalesce all missed occurrences into at most one catch-up run once awake and online.
    #[default]
    RunOnce,
    /// Skip missed occurrences and advance to the next future slot.
    Skip,
}

/// Agent automation and headless scheduler settings (`[agents.automations]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentAutomationSettings {
    /// Automatically register the headless login/boot scheduler service while at least one
    /// automation is enabled, and unregister it when none remain enabled.
    pub auto_start_service: bool,
    /// Keep the local OpenIDEA host alive in the background when windows close while local
    /// automations are enabled.
    pub keep_alive_in_background: bool,
    /// Prevent system idle sleep while an automated turn is running.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = AutomationPreventSleep)]
    pub prevent_sleep: AutomationPreventSleep,
    /// Default policy for scheduled occurrences missed during sleep, offline downtime, or reboot.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = AutomationMisfirePolicy)]
    pub misfire_policy: AutomationMisfirePolicy,
    /// Keep `openidea-server --daemon` alive across disconnects while the remote host has
    /// enabled scheduled automations.
    pub keep_remote_daemon_alive: bool,
    /// Automatically remove temporary automation worktrees when a run finishes with zero diff
    /// and zero commits.
    pub auto_clean_worktrees: bool,
    /// Maximum retained non-clean automation worktrees per automation before pruning oldest
    /// finished ones.
    pub max_dirty_worktrees: u32,
}

impl Default for AgentAutomationSettings {
    fn default() -> Self {
        Self {
            auto_start_service: false,
            keep_alive_in_background: true,
            prevent_sleep: AutomationPreventSleep::Ac,
            misfire_policy: AutomationMisfirePolicy::RunOnce,
            keep_remote_daemon_alive: true,
            auto_clean_worktrees: true,
            max_dirty_worktrees: 5,
        }
    }
}

/// A hand-edited value these settings don't know reads as the default, rather than
/// failing the whole settings file.
fn or_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    Ok(serde_json::from_value(serde_json::Value::deserialize(d)?).unwrap_or_default())
}

/// The built-in themes that were removed (#2981; the One Dark Pro plugin
/// maintains their look) and the built-in that stands in for each: read by
/// [`theme_id`], and the removal notice looks for them in settings files.
pub const REMOVED_THEMES: [(&str, &str); 2] = [("one-light", "light"), ("one-dark", "dark")];

/// A theme id, with the built-in themes that were removed read as the Islands theme of their kind.
fn theme_id<'de, D>(d: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let id = String::deserialize(d)?;
    Ok(match REMOVED_THEMES.iter().find(|(removed, _)| *removed == id.as_str()) {
        Some((_, stand_in)) => (*stand_in).to_owned(),
        None => id,
    })
}

/// [`AgentSettings::defaults`], keeping only the text values of each agent's table.
fn agent_defaults<'de, D>(d: D) -> Result<BTreeMap<String, BTreeMap<String, String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let serde_json::Value::Object(agents) = serde_json::Value::deserialize(d)? else { return Ok(BTreeMap::new()) };
    Ok(agents
        .into_iter()
        .filter_map(|(agent, options)| match options {
            serde_json::Value::Object(options) => Some((
                agent,
                options
                    .into_iter()
                    .filter_map(|(k, v)| match v {
                        serde_json::Value::String(v) => Some((k, v)),
                        _ => None,
                    })
                    .collect(),
            )),
            _ => None,
        })
        .collect())
}

/// How the agent's reasoning shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ThinkingDisplay {
    /// Open while it streams, folded once it ends.
    #[default]
    Auto,
    Expanded,
    Collapsed,
}

/// How tool calls between messages show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ToolCallDisplay {
    /// A run of calls is one line saying what they did ("Read 4 files · Edited 2 files").
    #[default]
    Grouped,
    /// Each call on its own line.
    Each,
}

/// The key that sends a message; the other one starts a new line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SendKey {
    #[default]
    Enter,
    ModEnter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum WhileRunning {
    #[default]
    Queue,
    Steer,
}

/// The approvals new agent tasks start with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum NewTaskApprovals {
    /// The agent's mode that approves everything without asking, when it has one.
    #[default]
    Bypass,
    /// A mode in which the agent asks before edits and commands.
    Ask,
}

/// How fast Read Aloud speaks agent replies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ReadAloudSpeed {
    Slow,
    #[default]
    Normal,
    Fast,
    Faster,
    Fastest,
}

/// Default auto-retry window for transient network outages during an active agent turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub enum NetworkRetryWindow {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "15m")]
    Minutes15,
    #[default]
    #[serde(rename = "1h")]
    Hour1,
    #[serde(rename = "4h")]
    Hours4,
    #[serde(rename = "24h")]
    Hours24,
}

impl NetworkRetryWindow {
    pub fn minutes(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Minutes15 => 15,
            Self::Hour1 => 60,
            Self::Hours4 => 240,
            Self::Hours24 => 1440,
        }
    }
}

/// How interrupted agent tasks are handled when a project reopens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ResumeInterruptedPolicy {
    /// Show Interrupted markers, banner and balloon; wait for the user to click Resume.
    #[default]
    Ask,
    /// Auto-resume tasks interrupted by an IDE restart or backend upgrade within 15 minutes.
    Restart,
    /// Auto-resume tasks interrupted by close, quit or restart within the session recovery window.
    Window,
    /// Settle quietly to Ready with no Interrupted markers or balloons.
    Off,
}

/// Which folders without an open window the MCP server still serves tools for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum McpBackgroundProjects {
    /// Only projects open in a window.
    #[default]
    Off,
    /// Also folders the user trusts: trusted projects, recent projects and the repositories inside
    /// trusted locations.
    Trusted,
    /// Only the folders in [`McpServerSettings::background_project_paths`] (and below them).
    Listed,
}

/// Agents › MCP Server: agents use the IDE's built-in tools.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct McpServerSettings {
    /// Serve the tools on [`Self::address`] while the IDE runs.
    pub enabled: bool,
    /// Run the tools that change the project or start processes without asking first
    /// (IDEA's brave mode). Read from the IDE's own settings only, never a project's.
    pub run_without_confirmation: bool,
    /// Finished agent tabs (`run_command`) the Run tool window shows; older ones are archived.
    pub agent_tab_limit: u32,
    /// Archived agent tabs kept; older ones are closed.
    pub agent_archive_limit: u32,
    /// The IP address to listen on: `127.0.0.1` (this computer only, the default), another
    /// address of this computer, or `0.0.0.0` / `::` for every address.
    pub address: String,
    /// Listen on [`Self::port`] in every run, rather than a free port each time, so HTTP clients and
    /// port forwards keep working after a restart.
    pub fixed_port: bool,
    /// The port of [`Self::fixed_port`].
    pub port: u16,
    /// Keep the bearer token across runs (in the app data, readable by this user only) rather than
    /// make a new one each run.
    pub fixed_token: bool,
    /// Serve tools for folders that have no open window (see [`McpBackgroundProjects`]); the
    /// project loads when an agent first asks for it.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = McpBackgroundProjects)]
    pub background_projects: McpBackgroundProjects,
    /// The folders [`McpBackgroundProjects::Listed`] serves, and the ones `Trusted` serves even
    /// when untrusted.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = Vec<String>)]
    pub background_project_paths: Vec<String>,
    /// Minutes a background project may go without a tool call before it is unloaded, at most
    /// 1440; 0 keeps it until the IDE quits.
    pub background_idle_minutes: u32,
    /// Background projects loaded at once, 1 to 32; the least recently used one makes room.
    pub background_project_limit: u32,
    /// Exposed IDE Tools turned off: the server neither lists nor runs them. Read from the IDE's
    /// own settings only, never a project's.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = Vec<String>)]
    pub disabled_tools: Vec<String>,
}

/// The default of [`McpServerSettings::port`].
pub const DEFAULT_MCP_PORT: u16 = 26371;
/// The default of [`McpServerSettings::address`]: this computer only.
pub const DEFAULT_MCP_ADDRESS: &str = "127.0.0.1";

impl Default for McpServerSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            run_without_confirmation: false,
            agent_tab_limit: 1,
            agent_archive_limit: 999,
            address: DEFAULT_MCP_ADDRESS.to_owned(),
            fixed_port: true,
            port: DEFAULT_MCP_PORT,
            fixed_token: false,
            background_projects: McpBackgroundProjects::Off,
            background_project_paths: Vec::new(),
            background_idle_minutes: 30,
            background_project_limit: 8,
            disabled_tools: Vec::new(),
        }
    }
}

/// Tools › Download sources: mirrors the installer tries, in order, when `github.com` is slow
/// or unreachable.
///
/// A mirror is a proxy prefix: the official URL is appended to it unchanged
/// (`https://mirror.example/https://github.com/o/r/releases/download/…`), which is what the
/// public GitHub proxies speak. Only `github.com` downloads are affected — those proxies
/// hard-code that host, so Eclipse JDT LS and Open VSX keep their official addresses. Empty by
/// default, so every download stays on its official host until the user opts in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolDownloadSettings {
    /// Proxy prefixes prepended to `https://github.com/…` archive addresses only, separated by
    /// commas or whitespace and tried in order before the official host; empty keeps every
    /// download on its official host.
    pub github_mirror: String,
    /// Package registries only as configured (a company Nexus or Artifactory): npm and pnpm
    /// installs and update checks never retry against the public npm registry, and the IDE
    /// fetches nothing from public package registries itself (the JUnit Platform launcher from
    /// Maven Central, dependency version completion from Maven Central, npm, PyPI and
    /// crates.io). Off by default.
    pub configured_registries_only: bool,
    /// The managed Vue Language Server release. Empty selects it from the project's Vue dependency.
    pub vue_language_server_version: String,
    /// System Settings › Updates: look for newer versions of the language servers and debuggers
    /// the IDE installed, once a day.
    pub auto_check_updates: bool,
    /// Download release archives for installation at the next startup. npm updates stay manual.
    pub auto_download_updates: bool,
}

impl Default for ToolDownloadSettings {
    fn default() -> Self {
        Self {
            github_mirror: String::new(),
            configured_registries_only: false,
            vue_language_server_version: String::new(),
            auto_check_updates: true,
            auto_download_updates: false,
        }
    }
}

/// Tools › Mobile Pairing: how phones pair with this machine (`[mobile]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct MobileSettings {
    /// The relay URLs pairing tries, separated by commas or whitespace
    /// (`https://relay.example:3340`); defaults to the built-in relay. For a self-hosted
    /// relay, to cut latency or when the built-in one is unreachable. Takes effect on restart.
    pub relay_urls: String,
}

impl Default for MobileSettings {
    fn default() -> Self {
        Self { relay_urls: "https://122.51.164.233".to_string() }
    }
}

/// The store Settings Sync keeps the settings repository in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SettingsSyncBackend {
    #[default]
    Git,
    Webdav,
}

/// Settings › Settings Sync: where the IDE settings sync through, and what syncs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct SettingsSyncSettings {
    /// Which store holds the settings repository.
    pub backend: SettingsSyncBackend,
    /// Clone URL (a secret GitHub Gist's works too, though anyone with its link can read it);
    /// empty = sync off.
    pub repository: String,
    /// WebDAV collection URL (Jianguoyun, Nextcloud, Alist…); empty = sync off.
    pub webdav_url: String,
    /// WebDAV user; the password lives in the OS credential store, never here.
    pub webdav_username: String,
    /// Filled from the credential store for the Settings dialog; a settings write takes it
    /// out and saves it there, so it never reaches the settings file.
    pub webdav_password: String,
    /// Sync on startup and after the settings change, besides Sync Now.
    pub auto: bool,
    pub appearance: bool,
    /// Editor settings, color schemes, code style, inspections and spelling.
    pub editor: bool,
    pub keymaps: bool,
    /// Every other setting that is not machine-specific.
    pub other: bool,
    /// Live, file and postfix templates.
    pub templates: bool,
    pub macros: bool,
    /// Tool window layouts and view options.
    pub ui: bool,
    /// The list of installed plugins: missing ones are offered, never installed or removed.
    pub plugins: bool,
}

impl Default for SettingsSyncSettings {
    fn default() -> Self {
        Self {
            backend: SettingsSyncBackend::Git,
            repository: String::new(),
            webdav_url: String::new(),
            webdav_username: String::new(),
            webdav_password: String::new(),
            auto: true,
            appearance: true,
            editor: true,
            keymaps: true,
            other: true,
            templates: true,
            macros: true,
            ui: true,
            plugins: true,
        }
    }
}

/// Absent profiles retain automatic discovery for existing projects.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct CMakeSettings {
    /// Serialized as `null` when absent, so `cmake.profiles` stays a known settings key.
    #[specta(optional)]
    pub profiles: Option<Vec<CMakeProfile>>,
    /// `true` ignores `CMakePresets.json` / `CMakeUserPresets.json`; otherwise every visible
    /// configure preset whose condition holds is listed after the explicit profiles.
    pub ignore_presets: bool,
    /// Configure presets (by name) enabled as profiles. As in CLion, a preset is listed but
    /// disabled until enabled here.
    pub enabled_presets: Vec<String>,
    /// The profile (by name) that build, run and debug use, as CLion's toolbar switcher;
    /// empty or unknown = the first enabled one.
    pub active_profile: String,
}

/// The presets a profile made from `CMakePresets.json` runs with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct CMakePresetRef {
    pub configure: String,
    /// The first build preset of `configure`, used by `cmake --build --preset`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub build: Option<String>,
    /// The first test preset of `configure`, used by `ctest --preset`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub test: Option<String>,
    /// Cache variables the resolved preset sets itself, read when presets are loaded (never
    /// saved): a toolchain does not override them.
    #[serde(skip)]
    #[specta(skip)]
    pub cache_variables: Vec<String>,
    /// The preset names a toolchain file, which picks the compilers.
    #[serde(skip)]
    #[specta(skip)]
    pub toolchain_file: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct CMakeProfile {
    pub name: String,
    pub build_type: String,
    pub generator: String,
    pub cmake_args: Vec<String>,
    /// Empty uses cmake-build-<lowercase build type>.
    pub build_dir: String,
    pub build_args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// `false` keeps the profile listed but unused (CLion's "Enable profile").
    pub enabled: bool,
    /// Toolchain name (Settings › Toolchains); empty = the default (first) toolchain.
    pub toolchain: String,
    /// Set only on the profiles made from presets: configure with `cmake --preset`, and the
    /// generator and cache variables come from the preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub preset: Option<CMakePresetRef>,
    /// Resolved from the toolchain when profiles are put to use (never saved): the `cmake`
    /// to run (`ctest` next to it) and the debugger to prefer.
    #[serde(skip)]
    #[specta(skip)]
    pub cmake_program: Option<std::path::PathBuf>,
    #[serde(skip)]
    #[specta(skip)]
    pub debugger: Option<std::path::PathBuf>,
}

impl Default for CMakeProfile {
    fn default() -> Self {
        Self {
            name: "Debug".into(),
            build_type: "Debug".into(),
            generator: String::new(),
            cmake_args: Vec::new(),
            build_dir: String::new(),
            build_args: Vec::new(),
            env: BTreeMap::new(),
            enabled: true,
            toolchain: String::new(),
            preset: None,
            cmake_program: None,
            debugger: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ToolchainKind {
    /// Tools from the chosen paths, else from `PATH`.
    #[default]
    System,
    /// A MinGW / MSYS2 directory: its `bin` goes first on `PATH`, with gcc, g++,
    /// mingw32-make and gdb from there.
    #[serde(rename = "mingw")]
    MinGw,
    /// A Visual Studio installation: configure, build and run get the environment its
    /// `vcvarsall.bat` sets up (Windows only).
    #[serde(rename = "visualStudio")]
    VisualStudio,
}

/// Build, Execution, Deployment › Toolchains (IDE-wide, as in CLion). Empty fields are
/// detected from the toolchain installation when it has them, else from `PATH`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct Toolchain {
    pub name: String,
    pub kind: ToolchainKind,
    /// The MinGW directory (the one holding `bin`), or the Visual Studio installation directory.
    pub path: String,
    /// `vcvarsall.bat`'s architecture argument (`x64`, `x86`, `x64_arm64` …); empty is the host's.
    pub arch: String,
    pub cmake: String,
    /// `CMAKE_MAKE_PROGRAM`: make, mingw32-make, nmake or ninja.
    pub build_tool: String,
    pub c_compiler: String,
    pub cxx_compiler: String,
    pub debugger: String,
    /// A script (`.sh`, or `.bat` / `.cmd` on Windows) run before the toolchain's tools; the
    /// variables it sets reach CMake, the build, and the programs it runs. Empty = none.
    pub environment_file: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolSettings {
    /// Executable to launch instead of the managed / `PATH` one; empty = auto-detect.
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct LanguageServerSettings {
    /// `false` keeps the server from starting for any language.
    pub enabled: bool,
    /// Executable to launch instead of the definition's; required for a server
    /// defined here (one with `languages`).
    pub command: String,
    /// Replaces the definition's arguments.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub args: Option<Vec<String>>,
    /// Added to the server's environment.
    pub env: BTreeMap<String, String>,
    /// Merged over the definition's `initializationOptions` (sent once at startup).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional, type = Option<specta_typescript::Unknown>)]
    pub initialization_options: Option<serde_json::Value>,
    /// Answers the server's `workspace/configuration` requests; changes are pushed
    /// with `workspace/didChangeConfiguration` without a restart.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional, type = Option<specta_typescript::Unknown>)]
    pub settings: Option<serde_json::Value>,
    /// Language ids a server defined here serves (`python`); empty for the servers
    /// of the language definitions.
    pub languages: Vec<String>,
    /// Files marking a workspace root for a server defined here (`pyproject.toml`).
    pub root_markers: Vec<String>,
    /// Replaces the definition's `features`: what the server is used for
    /// (`code-action`, `hover`, …); an empty list means everything.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub features: Option<Vec<String>>,
    /// Replaces the definition's `code-action-kinds` (`refactor`); an empty
    /// list keeps every kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub code_action_kinds: Option<Vec<String>>,
}

impl Default for LanguageServerSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            command: String::new(),
            args: None,
            env: BTreeMap::new(),
            initialization_options: None,
            settings: None,
            languages: Vec::new(),
            root_markers: Vec::new(),
            features: None,
            code_action_kinds: None,
        }
    }
}

impl LanguageServerSettings {
    /// A server defined in settings rather than by a language definition.
    pub fn is_custom(&self) -> bool {
        !self.languages.is_empty()
    }
}

impl Settings {
    /// The configured executable for `command`, if any (`~/` not yet expanded).
    pub fn tool_path(&self, command: &str) -> Option<&str> {
        self.tools.get(command).map(|t| t.path.trim()).filter(|p| !p.is_empty())
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            general: GeneralSettings::default(),
            appearance: AppearanceSettings::default(),
            editor: EditorSettings::default(),
            keymap: default_keymap().into(),
            files: FileSettings::default(),
            keymap_overrides: BTreeMap::new(),
            custom_keymaps: BTreeMap::new(),
            notifications: NotificationSettings::default(),
            proxy: ProxySettings::default(),
            languages: LanguagesSettings::default(),
            project_structure: ProjectStructureSettings::default(),
            vcs: VcsSettings::default(),
            build: BuildSettings::default(),
            console: ConsoleSettings::default(),
            debugger: DebuggerSettings::default(),
            run: RunSettings::default(),
            terminal: TerminalSettings::default(),
            external_diff: ExternalDiffSettings::default(),
            actions_on_save: ActionsOnSaveSettings::default(),
            external_tools: Vec::new(),
            tools: BTreeMap::new(),
            language_servers: BTreeMap::new(),
            tool_downloads: ToolDownloadSettings::default(),
            inspections: InspectionSettings::default(),
            spelling: SpellingSettings::default(),
            ssh: SshSettings::default(),
            remote_development: RemoteDevelopmentSettings::default(),
            deployment: DeploymentSettings::default(),
            run_targets: Vec::new(),
            cmake: CMakeSettings::default(),
            toolchains: Vec::new(),
            agents: AgentSettings::default(),
            mcp_server: McpServerSettings::default(),
            agent_security: AgentSecuritySettings::default(),
            scopes: Vec::new(),
            json_schemas: Vec::new(),
            file_colors: FileColorSettings::default(),
            database: DatabaseSettings::default(),
            settings_sync: SettingsSyncSettings::default(),
            mobile: MobileSettings::default(),
            web_server: WebServerSettings::default(),
            plugins: BTreeMap::new(),
        }
    }
}

/// IDEA's keymap for the OS (`src/platform/keymaps/`).
fn default_keymap() -> &'static str {
    if cfg!(target_os = "macos") { "intellij-macos" } else { "intellij-windows" }
}

/// A named set of files: `file:src//*.ts && !file:*.test.ts` (project-relative path patterns
/// joined with `||`, `&&`, `!` and parentheses).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct NamedScope {
    pub name: String,
    pub pattern: String,
}

/// A schema for the JSON and YAML files matching `files`; wins over a built-in SchemaStore mapping.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct JsonSchemaMapping {
    pub name: String,
    /// A URL, or a file path relative to the project.
    pub schema: String,
    /// Project-relative paths or glob patterns (`config/*.json`, `**/*.app.yaml`).
    pub files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct FileColorSettings {
    pub enabled: bool,
    pub editor_tabs: bool,
    pub project_view: bool,
    /// Scope → colour; the first scope that holds a file gives its colour.
    pub colors: Vec<FileColor>,
}

impl Default for FileColorSettings {
    fn default() -> Self {
        let color = |scope: &str, color: &str| FileColor { scope: scope.into(), color: color.into() };
        Self {
            enabled: true,
            editor_tabs: true,
            project_view: true,
            colors: vec![color("Non-Project Files", "yellow"), color("Tests", "green")],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct FileColor {
    /// A built-in scope (`Tests`, `Production`, `Project Files`, `Non-Project Files`) or a
    /// `scopes` entry, by name.
    pub scope: String,
    /// A palette name (`blue`, `green`, `orange`, `rose`, `violet`, `yellow`, `gray`) or `#rrggbb`.
    pub color: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct CustomKeymap {
    pub name: String,
    /// Bundled preset the keymap derives from, e.g. `intellij-macos`.
    pub parent: String,
    /// Action id → bindings on top of `parent`; an empty list unbinds.
    pub overrides: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct GeneralSettings {
    pub reopen_last_project: bool,
    pub confirm_exit: bool,
    /// When on, the last window closes instead of showing the Welcome screen.
    pub close_without_welcome: bool,
    /// When on, closing a window drops its saved editor tabs, so they are not restored next time.
    pub close_tabs_with_window: bool,
    /// Where Open… puts a project while one is open: `ask` | `new` | `same` | `attach`.
    pub open_project_in: String,
    /// What closing a remote development window does with its backend: `ask` | `keep` | `stop`.
    pub close_remote_window: String,
    /// Initial folder of the Open / Clone dialogs; empty = the OS default.
    pub default_project_directory: String,
    /// Save all files after `idle_seconds` without input.
    pub save_on_idle: bool,
    pub idle_seconds: u32,
    /// Hibernate background project tabs that have not been focused for `hibernate_inactive_tabs_minutes`.
    pub hibernate_inactive_tabs: bool,
    pub hibernate_inactive_tabs_minutes: u32,
    pub date_format: DateFormatSettings,
    /// File › Power Save Mode: no automatic popups (completion, parameter info,
    /// quick documentation) or background highlighting (usages, code vision).
    pub power_save_mode: bool,
    /// File › Rename Project… (project layer): the name shown for the project; empty = its folder name.
    pub project_name: String,
    /// Where updates come from: `auto` (the CNB mirror for the Chinese UI, else GitHub) | `github` | `cnb`.
    pub update_source: String,
    /// `stable` | `nightly`; defaults to the running build's channel.
    pub update_channel: String,
    pub auto_check_updates: bool,
    /// System Settings › Updates: open the What's New page after the app starts a new version.
    pub show_whats_new_after_update: bool,
    /// The version the app last started with, so the first start after an update is recognisable.
    pub last_run_version: String,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            reopen_last_project: true,
            confirm_exit: true,
            close_without_welcome: false,
            close_tabs_with_window: false,
            open_project_in: "ask".into(),
            close_remote_window: "ask".into(),
            default_project_directory: String::new(),
            save_on_idle: false,
            idle_seconds: 15,
            hibernate_inactive_tabs: false,
            hibernate_inactive_tabs_minutes: 30,
            date_format: DateFormatSettings::default(),
            power_save_mode: false,
            project_name: String::new(),
            update_source: "auto".into(),
            update_channel: crate::updates::UpdateChannel::of_version(env!("CARGO_PKG_VERSION")).as_str().into(),
            auto_check_updates: true,
            show_whats_new_after_update: true,
            last_run_version: String::new(),
        }
    }
}

/// System Settings › Date Formats (Git log, Local History, blame).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct DateFormatSettings {
    /// Use `pattern` / `use24_hour` instead of the system locale's format.
    pub override_system: bool,
    /// `dd`, `MM`, `MMM`, `yy`, `yyyy` placeholders.
    pub pattern: String,
    pub use24_hour: bool,
    /// "Today", "Yesterday", "5 min ago".
    pub pretty: bool,
}

impl Default for DateFormatSettings {
    fn default() -> Self {
        Self { override_system: false, pattern: "dd.MM.yyyy".into(), use24_hour: true, pretty: true }
    }
}

/// Notifications page: global switches and the per-group display type.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct NotificationSettings {
    pub balloons: bool,
    pub sound: bool,
    /// Mirror balloon notifications to the OS when no OpenIDEA window is focused.
    #[serde(default = "default_true")]
    pub system_notifications: bool,
    /// Terminal command completions (#3712): `off` | `longRunning` | `all`.
    pub terminal_completion: String,
    /// `longRunning`: the run time a finished command must reach, in seconds.
    pub terminal_threshold_seconds: u32,
    /// Group id → display; groups not listed use their default.
    pub groups: BTreeMap<String, NotificationGroupSettings>,
}

fn default_true() -> bool {
    true
}

fn default_terminal_completion() -> String {
    "longRunning".to_owned()
}

fn default_terminal_threshold_seconds() -> u32 {
    10
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            balloons: true,
            sound: false,
            system_notifications: true,
            terminal_completion: default_terminal_completion(),
            terminal_threshold_seconds: default_terminal_threshold_seconds(),
            groups: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct NotificationGroupSettings {
    /// `balloon` | `sticky` | `none`
    pub display: String,
    /// Also list it in the Notifications tool window.
    pub log: bool,
}

impl Default for NotificationGroupSettings {
    fn default() -> Self {
        Self { display: "balloon".into(), log: true }
    }
}

/// Where the Navigation Bar (the file path breadcrumbs) is shown. Mirrors
/// IDEA's `View | Appearance | Navigation Bar` (Top / Status Bar / Don't show).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum NavigationBarPosition {
    /// Above the editor, below the main menu / toolbar.
    Top,
    /// In the footer, next to the status bar widgets — the default, matching
    /// where the bar lived before the three-state choice existed.
    #[default]
    StatusBar,
    /// Not shown at all.
    Hidden,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AppearanceSettings {
    /// A built-in theme id (`light`, `dark`, `dark-hc`, …), `system` (legacy
    /// "Sync with OS"), or a plugin's theme: `plugin:<plugin-id>/<theme-id>`.
    #[serde(deserialize_with = "theme_id")]
    #[specta(type = String)]
    pub theme: String,
    pub accent: String,
    pub ui_font_size: f32,
    pub locale: String,
    /// Follow the OS light/dark mode with the preferred themes below.
    pub sync_with_os: bool,
    #[serde(deserialize_with = "theme_id")]
    #[specta(type = String)]
    pub preferred_light_theme: String,
    #[serde(deserialize_with = "theme_id")]
    #[specta(type = String)]
    pub preferred_dark_theme: String,
    /// A plugin's file icon theme (`<plugin-id>/<theme-id>`); empty = the built-in icons.
    pub file_icon_theme: String,
    pub file_icon_theme_options: BTreeMap<String, FileIconThemeOptions>,
    /// IDE zoom in percent (50–300).
    pub zoom: u32,
    /// Apply `ui_font_family` / `ui_font_size` (otherwise the theme's).
    pub use_custom_font: bool,
    pub ui_font_family: String,
    /// Font tried when `ui_font_family` lacks a glyph; empty = none.
    pub ui_font_fallback: String,
    pub contrast_scrollbars: bool,
    /// Adjust colours for red-green vision deficiency.
    pub red_green_vision: bool,
    /// Turn off animations and transitions (also on when the OS asks for reduced motion).
    pub reduce_motion: bool,
    pub different_tool_window_background: bool,
    pub compact_mode: bool,
    /// IDEA "Use smaller indents in trees": tool window trees indent less per level.
    pub small_tree_indents: bool,
    /// Trees that opt in (the Project view) keep the folders containing the top row pinned while scrolling.
    pub tree_sticky_scroll: bool,
    /// Most folders the sticky stack holds (1-20).
    pub tree_sticky_scroll_max_rows: u8,
    /// Linux: WebKit animates each mouse wheel step
    pub smooth_scrolling: bool,
    pub full_path_in_title: bool,
    /// Project tabs of a window group take the width of their names instead of sharing the row.
    pub project_tabs_fit_names: bool,
    pub project_colors_in_toolbar: bool,
    /// Spread the project colour across the toolbar instead of centring it on the project icon.
    pub project_color_full_width: bool,
    /// Strength of the project colour tint in the window header, in percent (10–70).
    pub project_color_strength: u8,
    pub dnd_with_alt_only: bool,
    pub menu_icons: bool,
    /// `hamburger` | `merged` | `toolbar` (a separate row): main menu presentation in the frameless title bar.
    pub main_menu_style: String,
    /// A lone Alt press focuses or opens the main menu (IDEA `ide.windows.main.menu.focus.on.alt`).
    pub main_menu_alt: bool,
    pub menu_mnemonics: bool,
    /// Settings open in a native window of their own (IDEA parity); off opens them
    /// as a dialog inside the project window, which needs no new webview.
    pub settings_in_separate_window: bool,
    /// `subpixel` | `greyscale` | `none`
    pub ide_antialiasing: String,
    pub editor_antialiasing: String,
    pub show_tool_window_bars: bool,
    pub show_tool_window_names: bool,
    pub show_tool_window_badges: bool,
    pub widescreen_tool_windows: bool,
    /// Each tool window keeps its own size; off, the windows of a side share one.
    pub remember_tool_window_sizes: bool,
    /// Tool window shortcuts hide an open unfocused window right away instead of focusing it first.
    pub toggle_tool_windows_on_shortcut: bool,
    /// Stripe buttons offer "Open In": a tool window's panel can open in another area than its button's.
    pub tool_window_open_in: bool,
    /// View › Appearance › Toolbar; hidden leaves IDEA's compact window header.
    pub show_main_toolbar: bool,
    pub show_status_bar: bool,
    /// The tab bar switching between open project windows; off hides it in every window.
    pub show_project_tabs: bool,
    /// The project window switcher in the left sidebar; opt-in, so it starts off.
    pub show_project_window_rail: bool,
    /// View › Appearance › Navigation Bar: the file path breadcrumbs, shown in
    /// the status bar by default, above the editor, or not at all.
    pub navigation_bar: NavigationBarPosition,
    /// Status bar widgets shown (`true`) or hidden (`false`) by the user
    /// (status bar context menu); widgets not listed use their default.
    pub status_bar_widgets: BTreeMap<String, bool>,
    /// Customize Main Toolbar; `None` = the default toolbar.
    pub main_toolbar: Option<MainToolbarSettings>,
    /// Appearance › Background Image: an image shown through the IDE window.
    pub background_image: BackgroundImageSettings,
    /// Translucent, blurred surfaces over the background image. `None` follows the
    /// selected theme: its `glass` defaults, or off.
    pub glass: Option<GlassSettings>,
    /// Appearance › Presentation Assistant: the name and shortcut of each action run.
    pub presentation_assistant: PresentationAssistantSettings,
}

/// Appearance › Glass: translucent, blurred surfaces that let the background image show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct GlassSettings {
    pub enabled: bool,
    /// Percent, 0–100: how opaque the workbench surfaces stay (100 is opaque).
    pub ui_solidity: u8,
    /// Percent, 0–100: how opaque menus, popups and dialogs stay.
    pub popup_solidity: u8,
    /// Blur radius in pixels, 0–40.
    pub blur: u8,
    /// Percent, 100–300.
    pub saturation: u16,
}

impl Default for GlassSettings {
    fn default() -> Self {
        Self { enabled: false, ui_solidity: 30, popup_solidity: 50, blur: 24, saturation: 180 }
    }
}

/// Appearance › Presentation Assistant: shows the name and shortcut of each action the user runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct PresentationAssistantSettings {
    pub enabled: bool,
    /// `small` | `medium` | `large`.
    pub size: String,
    /// How long each popup stays, in seconds.
    pub duration_seconds: u32,
    /// `top-left`, `top`, `top-right`, `bottom-left`, `bottom` or `bottom-right` of the window.
    pub position: String,
    /// Also show the shortcut of the other platform's keymap (macOS ⇄ Windows/Linux).
    pub alternate_keymap: bool,
}

impl Default for PresentationAssistantSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            size: "medium".into(),
            duration_seconds: 4,
            position: "bottom".into(),
            alternate_keymap: false,
        }
    }
}

/// Appearance › Background Image. An empty `path` shows no image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct BackgroundImageSettings {
    pub path: String,
    /// Percent, 0–100.
    pub opacity: u8,
    /// `scale` (cover the window) | `plain` (original size) | `tile`.
    pub fill: String,
    /// Where the image is anchored: `center`, `top-left`, `top`, `top-right`, `left`, `right`,
    /// `bottom-left`, `bottom`, `bottom-right`.
    pub anchor: String,
}

impl Default for BackgroundImageSettings {
    fn default() -> Self {
        Self { path: String::new(), opacity: 15, fill: "scale".into(), anchor: "center".into() }
    }
}

/// Main toolbar entries per side, in order: title widget ids (`project`,
/// `vcs.branch`…) or `action:<id>`. Widgets in neither list nor `hidden`
/// (registered later) keep their default place.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct FileIconThemeOptions {
    pub groups: BTreeMap<String, bool>,
    pub choices: BTreeMap<String, String>,
    pub hide_files: bool,
    pub hide_folders: bool,
    pub hollow_folders: bool,
    pub hide_ui_icons: bool,
    pub hide_psi_icons: bool,
    pub file_icons_for_code: bool,
    pub monochrome: Option<String>,
    pub saturation: Option<u8>,
    pub opacity: Option<u8>,
    pub icon_size: Option<u8>,
    pub row_height: Option<u8>,
    pub accent: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct MainToolbarSettings {
    pub left: Vec<String>,
    /// Centred in the toolbar (between the other two groups when they leave too little room).
    pub center: Vec<String>,
    pub right: Vec<String>,
    /// Widgets the user removed.
    pub hidden: Vec<String>,
}

/// IDEA's antialiasing default: Subpixel (ClearType) on Windows, Greyscale elsewhere.
fn default_antialiasing() -> String {
    if cfg!(target_os = "windows") { "subpixel".into() } else { "greyscale".into() }
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme: "light".into(),
            accent: "#3871e1".into(),
            ui_font_size: 13.0,
            locale: "en".into(),
            sync_with_os: false,
            preferred_light_theme: "light".into(),
            preferred_dark_theme: "dark".into(),
            file_icon_theme: String::new(),
            file_icon_theme_options: BTreeMap::new(),
            zoom: 100,
            use_custom_font: false,
            ui_font_family: "Inter".into(),
            ui_font_fallback: String::new(),
            contrast_scrollbars: false,
            red_green_vision: false,
            reduce_motion: false,
            different_tool_window_background: false,
            compact_mode: false,
            small_tree_indents: false,
            tree_sticky_scroll: false,
            tree_sticky_scroll_max_rows: 5,
            smooth_scrolling: true,
            full_path_in_title: false,
            project_tabs_fit_names: false,
            project_colors_in_toolbar: true,
            project_color_full_width: false,
            project_color_strength: 22,
            dnd_with_alt_only: false,
            menu_icons: true,
            main_menu_style: "hamburger".into(),
            main_menu_alt: true,
            menu_mnemonics: true,
            settings_in_separate_window: true,
            ide_antialiasing: default_antialiasing(),
            editor_antialiasing: default_antialiasing(),
            show_tool_window_bars: true,
            show_tool_window_names: false,
            show_tool_window_badges: true,
            widescreen_tool_windows: false,
            remember_tool_window_sizes: false,
            toggle_tool_windows_on_shortcut: false,
            tool_window_open_in: false,
            show_main_toolbar: true,
            show_status_bar: true,
            show_project_tabs: true,
            show_project_window_rail: false,
            navigation_bar: NavigationBarPosition::StatusBar,
            status_bar_widgets: BTreeMap::new(),
            main_toolbar: None,
            background_image: BackgroundImageSettings::default(),
            glass: None,
            presentation_assistant: PresentationAssistantSettings::default(),
        }
    }
}

/// Imported editor colour scheme on top of a built-in base.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CustomColorScheme {
    pub name: String,
    pub parent: String,
    pub attributes: BTreeMap<String, TextAttributesOverride>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct EditorSettings {
    pub font_family: String,
    pub font_size: f32,
    /// Largest document (in MiB) eligible for syntax analysis and language-server features.
    #[serde(deserialize_with = "code_insight_limit_mb")]
    #[specta(type = u8)]
    pub max_code_insight_file_size_mb: u8,
    pub line_height: f32,
    pub tab_size: u32,
    pub insert_spaces: bool,
    pub soft_wrap: bool,
    pub show_whitespace: bool,
    pub inlay_hints: bool,
    pub sticky_scroll: bool,
    pub format_on_save: bool,
    /// Editor colour scheme id; `theme-default` follows the IDE theme.
    pub color_scheme: String,
    /// Imported editor schemes, stored in user settings.
    pub custom_schemes: BTreeMap<String, CustomColorScheme>,
    /// Color Scheme edits: scheme id → attribute id → override.
    pub color_overrides: BTreeMap<String, BTreeMap<String, TextAttributesOverride>>,
    /// Color Scheme › Language Defaults › Semantic highlighting: local variables and
    /// parameters get a colour derived from their name (IDEA's rainbow identifiers).
    pub semantic_highlighting: bool,
    /// Color Scheme › Language Defaults › Dim inactive preprocessor code: grey out the
    /// `#if`/`#ifdef` branches clangd reports as inactive (C and C++).
    pub dim_inactive_code: bool,
    /// Docstring markup format whose tags and keywords the Python editor highlights
    /// (`plain`, `rest`, `epytext`, `google`, `numpy`).
    pub docstring_format: String,
    /// Color Scheme › Language Defaults › Rainbow brackets: `()`, `[]`, `{}` coloured by depth.
    pub rainbow_brackets: bool,
    /// The bracket kinds rainbow brackets colour.
    pub rainbow_bracket_kinds: RainbowBracketKinds,
    /// Colours the rainbow bracket depth cycles through (2–5).
    pub rainbow_bracket_colors: u32,
    pub ligatures: bool,
    /// Editor › Font and Tools › Terminal › Font: the font pickers list only monospaced fonts.
    pub only_monospaced_fonts: bool,
    /// Fallback font for glyphs the main font lacks; empty = none.
    pub fallback_font: String,
    /// Typography Settings › Main font weight (CSS 100–900), as IDEA.
    pub font_weight: u16,
    /// Typography Settings › Bold font weight: wherever the editor renders bold.
    pub bold_font_weight: u16,
    pub general: EditorGeneralSettings,
    pub appearance: EditorAppearanceSettings,
    pub breadcrumbs: BreadcrumbsSettings,
    pub completion: CompletionSettings,
    pub auto_import: AutoImportSettings,
    pub folding: FoldingSettings,
    pub tabs: EditorTabsSettings,
    pub smart_keys: SmartKeysSettings,
    pub code_editing: CodeEditingSettings,
    pub inlay: InlayHintsSettings,
    pub inline_completion: InlineCompletionSettings,
    /// Gutter icon groups turned off (`run`, `breakpoints`, `bookmarks`, `vcs`, `blame`).
    pub gutter_icons_disabled: Vec<String>,
    /// Opt-in gutter icon groups (off by default, `lambda`) turned on.
    pub gutter_icons_enabled: Vec<String>,
    pub show_gutter_icons: bool,
    pub code_style: CodeStyleSettings,
    pub encodings: EncodingSettings,
}

pub const DEFAULT_CODE_INSIGHT_LIMIT_MB: u8 = 5;
pub const MAX_CODE_INSIGHT_LIMIT_MB: u8 = 50;

fn code_insight_limit_mb<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    Ok(serde_json::Value::deserialize(d)?
        .as_u64()
        .and_then(|n| u8::try_from(n).ok())
        .filter(|n| (1..=MAX_CODE_INSIGHT_LIMIT_MB).contains(n))
        .unwrap_or(DEFAULT_CODE_INSIGHT_LIMIT_MB))
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            font_family: "JetBrains Mono".into(),
            font_size: 13.0,
            max_code_insight_file_size_mb: DEFAULT_CODE_INSIGHT_LIMIT_MB,
            line_height: 22.0,
            tab_size: 4,
            insert_spaces: true,
            soft_wrap: true,
            show_whitespace: false,
            inlay_hints: true,
            sticky_scroll: true,
            format_on_save: false,
            color_scheme: "theme-default".into(),
            color_overrides: BTreeMap::new(),
            custom_schemes: BTreeMap::new(),
            semantic_highlighting: false,
            dim_inactive_code: true,
            docstring_format: "rest".into(),
            rainbow_brackets: false,
            rainbow_bracket_kinds: RainbowBracketKinds::default(),
            rainbow_bracket_colors: 3,
            ligatures: false,
            only_monospaced_fonts: true,
            fallback_font: String::new(),
            font_weight: 400,
            bold_font_weight: 700,
            general: EditorGeneralSettings::default(),
            appearance: EditorAppearanceSettings::default(),
            breadcrumbs: BreadcrumbsSettings::default(),
            completion: CompletionSettings::default(),
            auto_import: AutoImportSettings::default(),
            folding: FoldingSettings::default(),
            tabs: EditorTabsSettings::default(),
            smart_keys: SmartKeysSettings::default(),
            code_editing: CodeEditingSettings::default(),
            inlay: InlayHintsSettings::default(),
            inline_completion: InlineCompletionSettings::default(),
            gutter_icons_disabled: Vec::new(),
            gutter_icons_enabled: Vec::new(),
            show_gutter_icons: true,
            code_style: CodeStyleSettings::default(),
            encodings: EncodingSettings::default(),
        }
    }
}

/// Color Scheme › Language Defaults › Rainbow brackets: which delimiters are coloured.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct RainbowBracketKinds {
    pub round: bool,
    pub square: bool,
    pub curly: bool,
    /// Type argument / parameter delimiters and markup tags, where the syntax tree marks them.
    pub angle: bool,
}

impl Default for RainbowBracketKinds {
    fn default() -> Self {
        Self { round: true, square: true, curly: true, angle: false }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct FileSettings {
    /// Save on focus loss / tab switch, like IDEA.
    pub auto_save: bool,
    /// Re-check open files against disk when the IDE window gains focus.
    pub sync_on_focus: bool,
    pub exclude: Vec<String>,
    /// Ignored Files and Folders: name patterns hidden everywhere; see [`crate::ignored`].
    pub ignored_names: Vec<String>,
    pub trim_trailing_whitespace: bool,
    pub ensure_final_newline: bool,
    /// Local History keeps changes from this many working days (days with changes), like IDEA.
    pub local_history_days: u32,
    /// Upper bound for a project's Local History in MB; the oldest revisions go first.
    pub local_history_max_mb: u32,
    /// File Types › Recognized File Types: the user's changes, by language id.
    pub file_types: BTreeMap<String, FileTypeAssociation>,
    /// Override File Type: file (project-relative and `/`-separated, or absolute) → language id.
    pub file_type_overrides: BTreeMap<String, String>,
    /// File Types › Files opened in associated applications: file-name patterns
    /// (`*.xlsx`) opened with the system application instead of an editor.
    pub associated_applications: Vec<String>,
    /// Compose detection choices, keyed by project-relative file path.
    pub compose_file_overrides: BTreeMap<String, ComposeFileOverride>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ComposeFileOverride {
    Kept,
    Excluded,
}

/// One language's file name and hashbang patterns on top of its definition.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct FileTypeAssociation {
    /// Added file name patterns: `*.foo`, `Jenkinsfile`, `Dockerfile.*` (`*` and `?` wildcards).
    pub patterns: Vec<String>,
    /// Patterns of the definition (`*.ext`, file names) the user removed.
    pub removed_patterns: Vec<String>,
    /// Interpreters run by a `#!` first line, e.g. `node` for `#!/usr/bin/env node`.
    pub hashbangs: Vec<String>,
}

impl Default for FileSettings {
    fn default() -> Self {
        Self {
            auto_save: true,
            sync_on_focus: true,
            exclude: vec!["**/.git".into(), "**/node_modules".into(), "**/target".into()],
            ignored_names: crate::ignored::DEFAULT_IGNORED_NAMES.iter().map(|s| (*s).into()).collect(),
            trim_trailing_whitespace: true,
            ensure_final_newline: true,
            local_history_days: 5,
            local_history_max_mb: 512,
            file_types: BTreeMap::new(),
            file_type_overrides: BTreeMap::new(),
            associated_applications: vec![
                "*.xlsx".into(),
                "*.xls".into(),
                "*.docx".into(),
                "*.doc".into(),
                "*.pptx".into(),
                "*.ppt".into(),
                "*.pdf".into(),
            ],
            compose_file_overrides: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct LanguagesSettings {
    /// User-registered installations by SDK kind. JDK and Python keep their existing lists.
    pub sdks: BTreeMap<String, Vec<String>>,
    /// Explicit plugin formatter, by language id. Empty entries use the normal formatter policy.
    pub plugin_formatters: BTreeMap<String, String>,
    pub python: PythonSettings,
    pub node: NodeSettings,
    pub php: PhpSettings,
    pub rust: RustSettings,
    pub go: GoSettings,
    pub typescript: TypeScriptSettings,
    pub prettier: ExternalFormatterSettings,
    pub oxfmt: ExternalFormatterSettings,
    pub biome: ExternalFormatterSettings,
    /// dprint formats every file its configuration covers: `languages` is unused.
    pub dprint: ExternalFormatterSettings,
    pub ruff: ExternalFormatterSettings,
    pub black: ExternalFormatterSettings,
    pub java: JavaSettings,
    pub ruby: RubySettings,
    pub markdown: MarkdownSettings,
    pub arduino: ArduinoSettings,
    pub zig: ZigSettings,
    pub flutter: FlutterSettings,
    pub swift: SwiftSettings,
    pub android: AndroidSettings,
    pub unity: UnitySettings,
    /// Build Tools › sbt.
    pub sbt: SbtSettings,
}

impl Default for LanguagesSettings {
    fn default() -> Self {
        Self {
            sdks: BTreeMap::new(),
            plugin_formatters: BTreeMap::new(),
            python: PythonSettings::default(),
            node: NodeSettings::default(),
            php: PhpSettings::default(),
            rust: RustSettings::default(),
            go: GoSettings::default(),
            typescript: TypeScriptSettings::default(),
            prettier: ExternalFormatterSettings::default(),
            oxfmt: ExternalFormatterSettings::default(),
            biome: ExternalFormatterSettings {
                languages: BIOME_LANGUAGES.iter().map(|&l| l.into()).collect(),
                ..ExternalFormatterSettings::default()
            },
            dprint: ExternalFormatterSettings { languages: Vec::new(), ..ExternalFormatterSettings::default() },
            ruff: ExternalFormatterSettings {
                languages: vec!["python".into()],
                ..ExternalFormatterSettings::default()
            },
            black: ExternalFormatterSettings {
                languages: vec!["python".into()],
                ..ExternalFormatterSettings::default()
            },
            java: JavaSettings::default(),
            ruby: RubySettings::default(),
            markdown: MarkdownSettings::default(),
            arduino: ArduinoSettings::default(),
            zig: ZigSettings::default(),
            flutter: FlutterSettings::default(),
            swift: SwiftSettings::default(),
            android: AndroidSettings::default(),
            unity: UnitySettings::default(),
            sbt: SbtSettings::default(),
        }
    }
}

/// Arduino tool discovery paths and default board FQBN, configured in `settings.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ArduinoSettings {
    pub cli: String,
    pub clangd: String,
    pub language_server: String,
    pub cli_config: String,
    pub fqbn: String,
}

/// Languages & Frameworks › Markdown. Like IDEA's, it is application-level only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct MarkdownSettings {
    /// Initial layout mode when opening or restoring a Markdown tab (`remember` uses the last chosen mode).
    pub default_view_mode: MarkdownDefaultViewMode,
    pub preview_layout: MarkdownPreviewLayout,
    /// Preview (and notebook Markdown cell) font size in px; unset follows the editor font size.
    pub preview_font_size: Option<u32>,
    /// How single newlines inside a paragraph are rendered in the Markdown preview.
    pub soft_line_breaks: MarkdownSoftLineBreaks,
    /// Whether `.mdx` previews ask before running JSX components/imports, run automatically in
    /// trusted projects, or stay in static safe mode.
    pub mdx_execution: MdxExecutionPolicy,
    /// "Detect commands that can be run right from Markdown files": gutter run icons on
    /// shell code blocks and on command lines in code blocks.
    pub run_commands: bool,
    /// Where those commands run; unset asks when the project and the file's folder differ.
    pub command_directory: Option<MarkdownCommandDirectory>,
}

impl Default for MarkdownSettings {
    fn default() -> Self {
        Self {
            default_view_mode: MarkdownDefaultViewMode::default(),
            preview_layout: MarkdownPreviewLayout::default(),
            preview_font_size: None,
            soft_line_breaks: MarkdownSoftLineBreaks::default(),
            mdx_execution: MdxExecutionPolicy::default(),
            run_commands: true,
            command_directory: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MarkdownDefaultViewMode {
    /// Remember the last layout mode chosen in a Markdown tab.
    #[default]
    Remember,
    /// Always open Markdown tabs in Editor Only mode.
    Editor,
    /// Always open Markdown tabs in Live Preview mode (MDX falls back to Editor and Preview).
    Live,
    /// Always open Markdown tabs in Editor and Preview mode.
    Split,
    /// Always open Markdown tabs in Preview Only mode.
    Preview,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MarkdownSoftLineBreaks {
    /// Standard Markdown: a single newline collapses into a space.
    #[default]
    Standard,
    /// Render each single newline inside a paragraph as a line break (`<br>`).
    Break,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MdxExecutionPolicy {
    #[default]
    Ask,
    Trusted,
    Off,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MarkdownPreviewLayout {
    #[default]
    SideBySide,
    Stacked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum MarkdownCommandDirectory {
    /// The project's root folder.
    Project,
    /// The Markdown file's parent folder.
    File,
}

impl LanguagesSettings {
    pub fn formatter(&self, tool: ExternalFormatter) -> &ExternalFormatterSettings {
        match tool {
            ExternalFormatter::Prettier => &self.prettier,
            ExternalFormatter::Oxfmt => &self.oxfmt,
            ExternalFormatter::Biome => &self.biome,
            ExternalFormatter::Dprint => &self.dprint,
            ExternalFormatter::Ruff => &self.ruff,
            ExternalFormatter::Black => &self.black,
        }
    }
}

/// A formatter that runs outside the language servers, with its own settings group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum ExternalFormatter {
    Prettier,
    Oxfmt,
    Biome,
    Dprint,
    Ruff,
    Black,
}

impl ExternalFormatter {
    /// The name of the tool in the tool registry.
    pub fn name(self) -> &'static str {
        match self {
            Self::Prettier => "prettier",
            Self::Oxfmt => "oxfmt",
            Self::Biome => "biome",
            Self::Dprint => "dprint",
            Self::Ruff => "ruff",
            Self::Black => "black",
        }
    }
}

/// The languages Biome formats (of those Prettier formats).
pub const BIOME_LANGUAGES: [&str; 8] =
    ["css", "graphql", "javascript", "javascriptreact", "typescript", "typescriptreact", "json", "jsonc"];

/// An external formatter (Prettier, oxfmt, Biome, dprint, Ruff, Black) and the languages it formats.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ExternalFormatterSettings {
    /// Empty path: project node_modules (Prettier/oxfmt/Biome/dprint), managed installation, then PATH.
    pub path: String,
    /// Ruff only: directory containing its configuration, or a configuration file.
    pub configuration_directory: String,
    pub languages: Vec<String>,
    /// Prefer this formatter even when a language server offers formatting.
    pub prefer: bool,
    pub run_on_save: bool,
    /// Ruff only: apply safe lint fixes (`ruff check --fix-only`) on save, independently of formatting.
    pub fix_on_save: bool,
}

impl Default for ExternalFormatterSettings {
    fn default() -> Self {
        Self {
            path: String::new(),
            configuration_directory: String::new(),
            languages: [
                "markdown",
                "yaml",
                "css",
                "scss",
                "less",
                "html",
                "graphql",
                "javascript",
                "javascriptreact",
                "typescript",
                "typescriptreact",
                "json",
                "jsonc",
                "vue",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            prefer: false,
            run_on_save: false,
            fix_on_save: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct PythonSettings {
    /// Project interpreter executable; empty = auto-detect (project venv, else `python3`);
    /// `target:<run-target-id>` = the Python of a Docker or Compose run target.
    pub interpreter: String,
    /// Activate the interpreter's virtualenv in new terminal sessions.
    pub activate_virtualenv: bool,
    /// Interpreters the user added to Settings › Python › All Interpreters (executable paths).
    /// Detection contributes the rest; `hidden_interpreters` removes some of them.
    pub interpreters: Vec<String>,
    /// Interpreters the user removed from that list, as executable paths: detection does
    /// not list them again.
    pub hidden_interpreters: Vec<String>,
    /// Hide interpreters that belong to another project (a virtualenv inside its folder).
    pub hide_other_project_interpreters: bool,
    /// Show each interpreter's path under its name on the interpreters page.
    pub show_interpreter_paths: bool,
    /// Folders the user added to an interpreter's `sys.path` (All Interpreters › Show Paths),
    /// by interpreter executable; absolute or `~/`.
    pub interpreter_paths: BTreeMap<String, Vec<String>>,
    /// Default test runner (Settings › Python › Testing): `auto` (pytest when the project uses
    /// it, else unittest), `pytest` or `unittest`.
    pub test_runner: String,
    /// What Profile runs Python under (Settings › Python › Profiler): `auto` (yappi when the
    /// interpreter can import it, else py-spy where it is installed and samples without root, else
    /// cProfile), `cprofile`, `py-spy` or `yappi`.
    pub profiler: String,
    /// Show matplotlib figures of Python runs in the Plots tool window (the IDE sets `MPLBACKEND`
    /// unless the run sets it); off: matplotlib's own window.
    pub show_plots_in_tool_window: bool,
}

impl Default for PythonSettings {
    fn default() -> Self {
        Self {
            interpreter: String::new(),
            activate_virtualenv: true,
            interpreters: Vec::new(),
            hidden_interpreters: Vec::new(),
            hide_other_project_interpreters: false,
            show_interpreter_paths: true,
            interpreter_paths: BTreeMap::new(),
            test_runner: "auto".into(),
            profiler: "auto".into(),
            show_plots_in_tool_window: true,
        }
    }
}

impl PythonSettings {
    /// What `interpreter` starts with when the project interpreter is a run target's.
    pub const TARGET_PREFIX: &str = "target:";

    /// The run target whose Python is the project interpreter (`target:<id>`), if one is.
    pub fn run_target(&self) -> Option<&str> {
        let id = self.interpreter.trim().strip_prefix(Self::TARGET_PREFIX)?.trim();
        (!id.is_empty()).then_some(id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct PhpSettings {
    /// `php` CLI executable; empty = the one on `PATH`.
    pub interpreter: String,
    /// Run PHP/Composer or Node/package-manager commands in this target; empty = project default, `local` = local.
    pub run_target: String,
    /// PHP version the language server checks the code against (`7.4`); empty = from
    /// `composer.json` (`config.platform.php`, else the lowest version `require.php` allows).
    pub language_level: String,
    /// Folders outside the project whose code the language server indexes too (a platform a
    /// module extends); absolute, `~/`, or relative to the project.
    pub include_paths: Vec<String>,
    /// Intelephense stub sets loaded on top of its defaults and the `ext-*` entries of
    /// `composer.json` (`wordpress`).
    pub stubs: Vec<String>,
    /// `composer.json` file (or its folder) used for the Composer install check, Auto PHP
    /// language level, and Intelephense `ext-*` stubs; empty = automatic discovery. Absolute,
    /// `~/`, or relative to the project.
    pub composer_json: String,
    /// PHPStan configuration file for checking saved files; empty = the `phpstan.neon`,
    /// `phpstan.neon.dist` or `phpstan.dist.neon` PHPStan finds in the project root. Absolute,
    /// `~/`, or relative to the project.
    pub phpstan_config: String,
    /// Laravel Pint configuration file for Reformat Code; empty = the `pint.json` beside the
    /// `vendor` folder of `vendor/bin/pint`. Absolute, `~/`, or relative to the project.
    pub pint_config: String,
    /// What Reformat Code formats PHP files with.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = PhpFormatterChoice)]
    pub formatter: PhpFormatterChoice,
}

/// The formatter of PHP files. `Auto`: PHP-CS-Fixer when the project has its configuration, else
/// Laravel Pint when it has `pint.json`, else the language server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum PhpFormatterChoice {
    #[default]
    Auto,
    PhpCsFixer,
    Pint,
    LanguageServer,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct RubySettings {
    /// Project interpreter executable; empty = auto-detect (`.ruby-version`, mise / asdf, else `ruby` on PATH).
    pub interpreter: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct NodeSettings {
    /// `node` executable; empty = the one on `PATH`.
    pub interpreter: String,
    /// Run PHP/Composer or Node/package-manager commands in this target; empty = project default, `local` = local.
    pub run_target: String,
    /// `npm` | `pnpm` | `yarn`; empty = detect from the lock file / `packageManager`.
    pub package_manager: String,
    /// Runtime for running JavaScript / TypeScript files: `node` | `bun` | `deno`; empty = from the
    /// project (`deno.json` → Deno, `bun.lock` → Bun, else Node.js).
    pub runtime: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct RustSettings {
    /// Directory holding `cargo` / `rustc`; empty = `PATH` / rustup default.
    pub toolchain: String,
    /// Standard library sources (`RUST_SRC_PATH`); empty = from the toolchain.
    pub stdlib: String,
    /// Run the external linter on save (rust-analyzer `checkOnSave`).
    pub check_on_save: bool,
    /// Also save Rust files shortly after typing stops, so the linter runs on the code being edited.
    pub check_on_the_fly: bool,
    /// `check` | `clippy` (rust-analyzer `check.command`).
    pub check_command: String,
    /// Extra arguments for rustfmt (rust-analyzer `rustfmt.extraArgs`), space-separated.
    pub rustfmt_args: String,
}

impl Default for RustSettings {
    fn default() -> Self {
        Self {
            toolchain: String::new(),
            stdlib: String::new(),
            check_on_save: true,
            check_on_the_fly: false,
            check_command: "check".into(),
            rustfmt_args: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ZigSettings {
    /// Directory holding the `zig` executable; empty = the one on `PATH`.
    pub zig: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct SwiftSettings {
    /// The Xcode (`Xcode.app` or its `Contents/Developer`) whose tools the project's sourcekit-lsp,
    /// `xcodebuild`, `xcrun` and terminals use, as `DEVELOPER_DIR`. Empty = the `xcode-select` one.
    pub xcode: String,
}

impl SwiftSettings {
    /// [`Self::xcode`] as a `DEVELOPER_DIR` value (`Xcode.app` gets `/Contents/Developer`); `None` when unset.
    pub fn developer_dir(&self) -> Option<std::path::PathBuf> {
        let xcode = self.xcode.trim();
        if xcode.is_empty() {
            return None;
        }
        let path = std::path::Path::new(xcode);
        Some(if path.extension().is_some_and(|e| e == "app") { path.join("Contents/Developer") } else { path.into() })
    }
}

/// Android Studio's "Android SDK Location" and build variants.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct AndroidSettings {
    /// Android SDK folder given to the project's children as `ANDROID_HOME`. Empty = `sdk.dir`
    /// of the project's `local.properties`, then `ANDROID_HOME` / `ANDROID_SDK_ROOT`, then the
    /// default folder.
    pub sdk: String,
    /// The build variant of each Android module, by Gradle path (`":app": "freeDebug"`); a
    /// module missing here uses its first `debug` variant.
    pub build_variants: BTreeMap<String, String>,
}

/// The Flutter plugin's "Flutter SDK path".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct FlutterSettings {
    /// Flutter SDK root (holding `bin/flutter`); its `flutter` and Dart replace the ones on
    /// `PATH`. Empty = `PATH`.
    pub sdk: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct UnitySettings {
    /// The running Unity Editor imports changes after a file of the project is saved, as its own
    /// Auto Refresh preference allows.
    pub refresh_on_save: bool,
}

impl Default for UnitySettings {
    fn default() -> Self {
        Self { refresh_on_save: true }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct GoSettings {
    /// Empty = the `go` on `PATH`.
    pub goroot: String,
    /// Empty = `go env GOPATH`.
    pub gopath: String,
    /// Format with gofumpt, a stricter gofmt (gopls `gofumpt`).
    pub gofumpt: bool,
    pub build_tags: GoBuildTags,
    pub modules: GoModules,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct GoModules {
    pub env: BTreeMap<String, String>,
    pub auto_vendor: bool,
}

impl Default for GoModules {
    fn default() -> Self {
        Self { env: BTreeMap::new(), auto_vendor: true }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct GoBuildTags {
    /// Empty values inherit the selected toolchain's defaults.
    pub os: String,
    pub arch: String,
    pub version: String,
    pub compiler: String,
    /// Empty = automatic, "1" = enabled, "0" = disabled.
    pub cgo: String,
    pub custom: String,
    pub experiments: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct JavaSettings {
    /// Project JDK home; empty = per module, the installed JDK matching the
    /// Java version it targets.
    pub jdk: String,
    /// Project Java language level (`8`, `11`, `17`, `21`, `25`); empty = SDK default.
    pub language_level: String,
    /// JDK home the Java language server (jdtls) runs on, apart from the project
    /// JDK (IDEA's "JDK for importer"); empty = the project JDK when new enough,
    /// else the first installed one that is.
    pub jdtls_jdk: String,
    /// Extra JVM options for the Java language server (jdtls), space-separated
    /// (VS Code's `java.jdt.ls.vmargs`).
    pub jdtls_vm_args: String,
    /// Share one JDT LS across builds in an ordinary project window; other windows remain separate.
    pub jdtls_shared: bool,
    /// JDK homes added by hand (Platform Settings › SDKs › Add JDK from Disk…), listed with the
    /// detected ones.
    pub added_jdks: Vec<String>,
    /// Build Tools › Maven.
    pub maven: MavenSettings,
    /// Build Tools › Gradle.
    pub gradle: GradleSettings,
}

/// Build Tools › Gradle.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct GradleSettings {
    /// Linked build directories; absent preserves automatic discovery, empty unlinks all builds.
    pub linked_projects: Option<Vec<String>>,
    /// Empty = Project JDK; otherwise a JDK home.
    pub jvm: String,
    pub distribution: GradleDistribution,
    /// Used only for the local distribution.
    pub home: String,
    /// Empty = Gradle's default user home.
    pub user_home: String,
    /// IDEA's "Build and run using": who builds and launches an Application main.
    pub run_using: GradleRunUsing,
}

/// IDEA's "Build and run using" for Gradle builds; IDEA defaults to Gradle.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum GradleRunUsing {
    /// A `JavaExec` task on the source set's runtime classpath (`gradleRun.gradle`).
    #[default]
    Gradle,
    /// The Java language server's classpath, launched by OpenIDEA.
    Ide,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum GradleDistribution {
    #[default]
    Wrapper,
    Local,
}

/// Build Tools › sbt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct SbtSettings {
    /// Linked build directories; absent preserves automatic discovery, empty unlinks all builds.
    /// Inside the opened project a folder is project-relative with forward slashes; outside it,
    /// the canonical absolute path.
    pub linked_projects: Option<Vec<String>>,
    /// sbt home (or its `sbt` executable); empty = the build's `sbt` script, else `sbt` on `PATH`.
    pub home: String,
}

/// Build Tools › Maven.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct MavenSettings {
    /// Discover POMs in the project in addition to manually linked reactors.
    pub auto_discover: bool,
    /// JDK home used to run Maven; empty = Project JDK, else the POM's Java version.
    pub runner_jre: String,
    /// Project-relative root POMs removed from the Maven project model.
    pub unlinked_projects: Vec<String>,
    /// POMs added as independent top-level projects. Inside the opened project the path is
    /// project-relative (`tools/pom.xml`); outside it, the canonical absolute path. Linking
    /// does not edit either POM.
    pub linked_projects: Vec<String>,
    /// Maven home (or its `mvn` executable); empty = the project's `mvnw`, else `mvn` on `PATH`.
    pub home: String,
    /// User `settings.xml` (`-s`); empty = `~/.m2/settings.xml`.
    pub user_settings: String,
    /// Toolchains file (`-t`); empty = `~/.m2/toolchains.xml`.
    pub toolchains: String,
    /// Local repository (`-Dmaven.repo.local`); empty = from `settings.xml`.
    pub local_repository: String,
    /// Run Maven through the Maven Daemon (`mvnd`) for faster builds. mvnd embeds
    /// its own Maven, so `home` and the project's `mvnw` are bypassed when it is on.
    pub daemon: bool,
    /// Maven Daemon home (or its `mvnd` executable); empty = `$MVND_HOME`, else
    /// `mvnd` on `PATH` / common install dirs. Only used when `daemon` is on.
    pub mvnd_home: String,
    /// Thread count of Maven builds (`-T`): a number of threads (`4`) or a core
    /// multiplier (`2C`, `2.5C`); empty = Maven's default (one thread per module).
    pub threads: String,
    /// Active Maven profiles (`-P`), comma-separated; empty leaves profiles to the POM/settings.
    pub active_profiles: String,
    /// Delegate IDE build/run actions to Maven: launches build with Maven (`javac`) instead of jdtls (ECJ).
    pub delegate_build: bool,
    /// Maven goals (`groupId:artifactId:goal`) the IDE may skip in compile phases. Empty by default.
    pub ignored_compile_goals: Vec<String>,
    /// Download `-sources.jar` of dependencies when the Java language server imports the
    /// project (jdtls `java.maven.downloadSources`). Off: sources are fetched on demand
    /// from a library class's Download Sources banner.
    pub download_sources: bool,
    /// Always update snapshots (`-U`): Maven checks remote repositories for newer SNAPSHOT
    /// dependencies on every sync, build and run, and jdtls on import (`java.maven.updateSnapshots`).
    pub update_snapshots: bool,
    /// Who runs the JUnit 5 tests of the gutter's Run / Debug.
    pub run_tests_using: MavenRunTestsUsing,
}

impl Default for MavenSettings {
    fn default() -> Self {
        Self {
            auto_discover: true,
            runner_jre: String::new(),
            unlinked_projects: Vec::new(),
            linked_projects: Vec::new(),
            home: String::new(),
            user_settings: String::new(),
            toolchains: String::new(),
            local_repository: String::new(),
            daemon: false,
            mvnd_home: String::new(),
            threads: String::new(),
            active_profiles: String::new(),
            delegate_build: false,
            ignored_compile_goals: Vec::new(),
            download_sources: false,
            update_snapshots: false,
            run_tests_using: MavenRunTestsUsing::Ide,
        }
    }
}

/// Build Tools › Maven › Run tests using. IDEA runs a Maven project's tests itself unless its build
/// and run actions are delegated to Maven.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MavenRunTestsUsing {
    /// OpenIDEA's JUnit Platform runner on the language server's test classpath (`java/junit-runner`).
    #[default]
    Ide,
    /// Surefire (`mvn test -Dtest=…`).
    Maven,
}

impl MavenSettings {
    /// Settings profiles followed by the Maven tool window's choices.
    pub fn profiles(&self, choices: &[String]) -> Vec<String> {
        let mut profiles = Vec::new();
        for profile in self.active_profiles.split(',').chain(choices.iter().map(String::as_str)).map(str::trim) {
            if !profile.is_empty() && !profiles.iter().any(|p| p == profile) {
                profiles.push(profile.to_owned());
            }
        }
        let excluded: Vec<String> =
            profiles.iter().filter_map(|p| p.strip_prefix(['!', '-']).map(str::to_owned)).collect();
        profiles.retain(|p| !excluded.contains(p));
        profiles
    }

    /// The `-T` value when it is one Maven accepts: a thread count (`4`) or a
    /// core multiplier with an optional decimal fraction (`1C`, `2.5C`).
    /// Anything else is dropped: a bad `-T` would make every Maven run fail.
    pub fn thread_count(&self) -> Option<&str> {
        let value = self.threads.trim();
        let number = value.strip_suffix('C').unwrap_or(value);
        let mut decimal = number.split('.');
        let well_formed = number.parse::<f64>().is_ok_and(|n| n > 0.0)
            && decimal.clone().count() <= 2
            && decimal.all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
        well_formed.then_some(value)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct TypeScriptSettings {
    /// `bundled` (the server's own TypeScript), `workspace` (`node_modules/typescript`),
    /// or a path to a TypeScript `lib` directory.
    pub version: String,
    /// tsserver heap limit in MB. `0` = automatic: 8192 when vtsls hosts the Vue
    /// plugin (hybrid mode; a Vue project's program alone needs ~3 GiB, and the
    /// vtsls default 3072 dies in a GC death spiral), else unset (vtsls default).
    pub tsserver_max_memory: u32,
    /// tsserver's log (`typescript.tsserver.log`). TypeScript: Open TS Server Log opens it.
    #[serde(deserialize_with = "or_default")]
    #[specta(type = TsServerLog)]
    pub tsserver_log: TsServerLog,
    /// Problems › TypeScript project errors: the project's own `tsc --watch` per root
    /// `tsconfig.json` reports the errors of files that are not open.
    pub watch_problems: bool,
}

impl Default for TypeScriptSettings {
    fn default() -> Self {
        Self {
            version: "bundled".into(),
            tsserver_max_memory: 0,
            tsserver_log: TsServerLog::Off,
            watch_problems: false,
        }
    }
}

/// tsserver's log verbosity, as vtsls' `typescript.tsserver.log` spells it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum TsServerLog {
    #[default]
    Off,
    Terse,
    Normal,
    RequestTime,
    Verbose,
}

/// Dependency scope for a module dependency or project library (IDEA's Modules › Dependencies).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum DependencyScope {
    #[default]
    Compile,
    Test,
    Runtime,
    Provided,
}

/// A project-level library (Project Structure › Libraries).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ProjectLibrary {
    pub name: String,
    /// Class archives (`.jar`) or class directories.
    pub classes: Vec<String>,
    /// Source archives (`-sources.jar`, `.zip`) or source directories.
    pub sources: Vec<String>,
    /// Documentation archives (`-javadoc.jar`) or directories.
    pub javadocs: Vec<String>,
    pub scope: DependencyScope,
}

/// A library class entry written as a jar glob: `dir/*.jar` → `(dir, false)`, `dir/**/*.jar` → `(dir, true)`.
pub fn split_jar_glob(entry: &str) -> Option<(&str, bool)> {
    let entry = entry.trim();
    if let Some(base) = entry.strip_suffix("/**/*.jar").or_else(|| entry.strip_suffix(r"\**\*.jar")) {
        return Some((base, true));
    }
    entry.strip_suffix("/*.jar").or_else(|| entry.strip_suffix(r"\*.jar")).map(|base| (base, false))
}

/// The `.jar` files in `dir` (and its subfolders when `recursive`), sorted by name per folder.
pub fn jar_files(dir: &std::path::Path, recursive: bool) -> Vec<std::path::PathBuf> {
    fn walk(dir: &std::path::Path, recursive: bool, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            match entry.file_type() {
                Ok(t) if t.is_dir() && recursive => walk(&path, true, out),
                Ok(t) if t.is_file() && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("jar")) => {
                    out.push(path)
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, recursive, &mut out);
    out
}

/// Dependency entry of a module (Project Structure › Modules › Dependencies).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ModuleDependency {
    /// `"library"` (references a `ProjectLibrary` by name or path) or `"module"` (references another module).
    pub kind: String,
    pub target: String,
    pub scope: DependencyScope,
    pub exported: bool,
}

/// Per-module Project Structure overrides (SDK, language level, output paths, dependencies).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ModuleStructureSettings {
    /// Module SDK home override; empty = inherit Project SDK.
    pub jdk: String,
    /// Module language level override; empty = inherit Project language level.
    pub language_level: String,
    /// Module compiler output directory override; empty = inherit Project compiler output.
    pub compiler_output: String,
    /// Module test compiler output directory override; empty = default.
    pub test_compiler_output: String,
    /// Additional module dependencies.
    pub dependencies: Vec<ModuleDependency>,
}

/// Framework facet attached to a module (Project Structure › Facets).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct FacetConfig {
    /// `"groovy"` | `"hibernate"` | `"jpa"` | `"javaee"` | `"kotlin"` | `"spring"` | `"web"`.
    pub kind: String,
    /// Module relative path (`"."` for root module).
    pub module: String,
    /// Deployment descriptor path (e.g. `src/main/webapp/WEB-INF/web.xml`, `src/main/resources/META-INF/persistence.xml`).
    pub descriptor: String,
    /// Web resource root directory for Web facets (e.g. `src/main/webapp`).
    pub web_root: String,
    /// Servlet version used when creating a missing web.xml; empty for older settings.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub descriptor_version: String,
}

impl FacetConfig {
    /// The folder a Web facet serves at `/`: its web root, else the folder holding its descriptor.
    pub fn web_dir(&self) -> String {
        let dir = self.web_root.trim();
        if !dir.is_empty() {
            return dir.to_owned();
        }
        let descriptor = self.descriptor.trim().replace('\\', "/");
        descriptor.strip_suffix("/WEB-INF/web.xml").unwrap_or_default().to_owned()
    }
}

/// Packaging type of a Project Structure artifact.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ArtifactKind {
    #[default]
    Jar,
    War,
    WarExploded,
}

/// Packaging artifact definition (Project Structure › Artifacts).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ArtifactConfig {
    pub name: String,
    pub kind: ArtifactKind,
    /// Module relative path (`"."` for root module).
    pub module: String,
    /// Output directory (relative to project root or absolute).
    pub output_directory: String,
    /// Main class for executable JAR artifacts.
    pub main_class: String,
    /// Project library names included in the packaged artifact (`WEB-INF/lib` or JAR manifest).
    pub include_libraries: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ProjectStructureSettings {
    /// Project-relative folders, `/`-separated.
    pub source_roots: Vec<String>,
    pub test_roots: Vec<String>,
    pub resource_roots: Vec<String>,
    pub test_resource_roots: Vec<String>,
    /// Excluded from the project tree, search and indexing.
    pub excluded: Vec<String>,
    /// Auto-detected roots (from `pom.xml`, `build.gradle`, `Cargo.toml`, …) the user unmarked.
    pub unmarked: Vec<String>,
    /// Content roots besides the project folder (absolute paths), shown and searched with it.
    pub content_roots: Vec<String>,
    /// Other projects (absolute paths) this project depends on; indexed and navigable like content roots.
    pub dependencies: Vec<String>,
    /// Per-workspace-member dependencies: member root (IPC path) → the roots it depends on.
    /// A member not listed here (or with an empty list) navigates only into itself.
    pub member_dependencies: BTreeMap<String, Vec<String>>,
    /// "Exclude files": `;`-separated name patterns (`*.log;tmp*`) excluded at any depth.
    pub exclude_files: String,
    /// Project compiler output directory (relative to project root or absolute; empty = default).
    pub compiler_output: String,
    /// Per-module SDK, language level, output paths and dependency overrides, keyed by module relative path (`"."` for root).
    pub modules: BTreeMap<String, ModuleStructureSettings>,
    /// Project-level libraries (`JAR`s / class folders / source archives).
    pub libraries: Vec<ProjectLibrary>,
    /// Module framework facets (`web`, `spring`, `jpa`).
    pub facets: Vec<FacetConfig>,
    /// Packaging artifacts (`jar`, `war`, `warExploded`).
    pub artifacts: Vec<ArtifactConfig>,
}

impl ProjectStructureSettings {
    /// Overrides belong to the module's full path, never just its directory name.
    pub fn module_settings(
        &self,
        root: &std::path::Path,
        module: &std::path::Path,
    ) -> Option<&ModuleStructureSettings> {
        self.modules.iter().find_map(|(key, settings)| (root.join(key) == module).then_some(settings))
    }

    /// The "Exclude files" name patterns.
    pub fn exclude_file_patterns(&self) -> Vec<String> {
        self.exclude_files.split(';').map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned).collect()
    }
}

impl Settings {
    /// `files.exclude`, the ignored names and the Project Structure excluded folders as globs.
    pub fn exclude_globs(&self) -> Vec<String> {
        let mut out = self.file_excludes();
        for dir in &self.project_structure.excluded {
            let dir = dir.trim().trim_matches('/');
            if !dir.is_empty() {
                out.push(format!("/{dir}"));
            }
        }
        out
    }

    /// `files.exclude`, `files.ignoredNames` and the Project Structure "Exclude files"
    /// patterns (a bare name matches at any depth).
    pub fn file_excludes(&self) -> Vec<String> {
        let mut out = self.files.exclude.clone();
        out.extend(self.files.ignored_names.iter().filter(|n| !n.trim().is_empty()).cloned());
        out.extend(self.project_structure.exclude_file_patterns().into_iter().filter(|p| !p.contains('/')));
        out
    }

    pub fn ignored_names(&self) -> crate::ignored::IgnoredNames {
        crate::ignored::IgnoredNames::new(&self.files.ignored_names)
    }
}

