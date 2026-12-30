//! Structured user preferences stored in `~/.config/morpheus/setup.json`.
//!
//! Each category groups related settings so new fields have a natural home
//! and the on-disk format stays readable. The [`Setup`] struct is the single
//! owner of the file: callers read fields through accessor methods and write
//! changes through [`Setup::save`]. A missing or corrupt file is treated as
//! defaults.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::mcp::McpConfig;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

pub mod settings;
pub mod speech;
pub mod stations;
pub mod stt;
pub mod voice;

// Top-level struct

/// Root object persisted as `~/.config/morpheus/setup.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, remote = "Self")]
pub struct Setup {
    pub appearance: Appearance,
    pub tools: Tools,
    pub routing: Routing,
    pub stations: stations::Stations,
    pub hooks: Hooks,
    pub providers: Providers,
    pub model: Model,
    /// The last agent mode the user selected, restored for NEW sessions
    /// (global mode persistence).
    pub mode: Mode,
    pub cache: Cache,
    /// Skill-discovery configuration (Settings screen).
    pub skills: SkillsConfig,
    /// Who may use the agent over WhatsApp (`morpheus whatsapp`). Defaults to
    /// the owner's own self-chat only; contacts and groups must be listed
    /// explicitly.
    pub whatsapp: WhatsAppConfig,
    /// Text-to-speech preferences, persisted even in builds without `speak`.
    pub tts: TtsConfig,
    /// Local speech-to-text preferences.
    pub stt: stt::SttConfig,
    /// Decision-model configuration (Settings screen; `setup.json` →
    /// `model_decision`). The section names what it configures - the
    /// resident decision model and its audited decisions - explicitly, for
    /// the user reading the file; the ONNX runtime is gated by the build
    /// feature (`onnx`), while this schema stays backend-agnostic and grows
    /// with new audited decisions as siblings of `termination`. Legacy
    /// aliases still deserialize: "checkup" (the pre-daemon section name).
    #[serde(rename = "model_decision", alias = "checkup")]
    pub decision: DecisionConfig,
    /// Master switch for the LSP engine (kept flat: it has no sub-options).
    pub lsp: bool,
    /// Registered MCP servers (empty when the user never added one, so
    /// legacy files without the section keep loading unchanged).
    pub mcp: McpConfig,
    pub github: GitHubSettings,
    /// User-registered ACP sub-agent harnesses (Settings screen). Each entry
    /// maps a public agent name to its launch command (`command args…`, the
    /// ACP registry's own convention). Empty when the user never registered
    /// one, so legacy files without the section keep loading unchanged.
    #[serde(default)]
    pub acp_agents: Vec<AcpAgentEntry>,
    /// Transport override for the native OpenCode/Kilo server path
    /// (`setup.json` → `native_transport`). Empty (the default) keeps the
    /// native transport; `"acp"` forces the generic ACP transport for that
    /// agent. An environment variable (`MORPHEUS_OPENCODE_TRANSPORT` /
    /// `MORPHEUS_KILO_TRANSPORT`) always wins over this value.
    #[serde(default)]
    pub native_transport: NativeTransport,
    /// User confidence in external agents, keyed by their model profile.
    pub agent_confidence: crate::agent_profiles::ConfidencePreferences,
    /// User-registered LLM provider endpoints (Settings screen). Each entry
    /// maps a public provider name to its base URL and API family - the
    /// same declarative shape Goose's custom providers use. Empty when the
    /// user never registered one, so legacy files without the section keep
    /// loading unchanged.
    #[serde(default)]
    pub custom_providers: Vec<CustomProviderEntry>,
    /// Terminal editor used by the file explorer (Ctrl+F). Empty: fall back
    /// to the first available of `nvim`, `vim`, `nano`.
    pub editor: String,
    /// Telemetry consent (Settings screen toggle). DEFAULT ON (opt-out,
    /// like the industry standard): the user can disable it in Settings or
    /// via `MORPHEUS_TELEMETRY=off`; CI environments are hard-off regardless.
    /// This flag is only the USER's choice - the effective consent still
    /// goes through `Telemetry::resolve` (env override + CI hard-off).
    pub telemetry: bool,
    /// Whether the one-time first-run telemetry consent box has already been
    /// answered. Persisted so the question is shown once and never again;
    /// the answer itself is stored in [`Self::telemetry`].
    pub telemetry_prompted: bool,
    /// Whether discovered model windows are resized to the reduced
    /// sweet-spot budget (`effective_context_window`). DEFAULT OFF: the
    /// full discovered window is used as-is.
    #[serde(default)]
    pub effective_context: bool,
    /// Raw bytes of the file this struct was last loaded from (or last
    /// wrote), kept as JSON text. NOT serialized - this is the merge
    /// baseline for [`Setup::save`]: with several morpheus processes sharing one
    /// config file, a save must re-read the disk, carry forward sections
    /// this process never touched, and only overwrite what actually
    /// changed here. Without it the second process's save clobbers the
    /// first's unrelated changes (the "settings keep vanishing" bug).
    #[serde(skip)]
    disk_snapshot: Option<String>,
    /// How long a save waits for a foreign process's config lock before
    /// skipping the write (the change stays in memory for the next save).
    /// Not persisted; only tests shrink it (a real holder is waited out).
    #[serde(skip)]
    pub(crate) lock_wait: Duration,
}

impl Serialize for Setup {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Setup::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for Setup {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = serde_json::Value::deserialize(deserializer)?;
        if let Some(root) = value.as_object_mut()
            && let Some(mut voice) = root.remove("voice")
        {
            // A canonical section or field takes precedence over legacy data.
            if let Some(noise_filter) = voice
                .as_object_mut()
                .and_then(|voice| voice.remove("noise_filter"))
            {
                let stt = root.entry("stt").or_insert_with(|| serde_json::json!({}));
                if let Some(stt) = stt.as_object_mut() {
                    stt.entry("noise_filter").or_insert(noise_filter);
                }
            }
            root.entry("tts").or_insert(voice);
        }
        Setup::deserialize(value).map_err(serde::de::Error::custom)
    }
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            appearance: Appearance::default(),
            tools: Tools::default(),
            routing: Routing::default(),
            stations: stations::Stations::default(),
            hooks: Hooks::default(),
            providers: Providers::default(),
            model: Model::default(),
            mode: Mode::default(),
            cache: Cache::default(),
            skills: SkillsConfig::default(),
            whatsapp: WhatsAppConfig::default(),
            tts: TtsConfig::default(),
            stt: stt::SttConfig::default(),
            decision: DecisionConfig::default(),
            lsp: true,
            mcp: McpConfig::default(),
            github: GitHubSettings::default(),
            acp_agents: Vec::new(),
            native_transport: NativeTransport::default(),
            agent_confidence: Default::default(),
            custom_providers: Vec::new(),
            editor: String::new(),
            telemetry: true,
            telemetry_prompted: false,
            effective_context: false,
            disk_snapshot: None,
            lock_wait: Duration::from_millis(250),
        }
    }
}

// Categories

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitHubSettings {
    /// Empty uses the current project's GitHub origin. Credentials live in the keyring.
    pub repository: String,
    pub approval_mode: GitHubApprovalMode,
    pub allowlist: Vec<crate::github::GitHubIdentity>,
    pub delegation: crate::github::issues::Routing,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitHubApprovalMode {
    #[default]
    AlwaysAsk,
    AskUnlessAllowlisted,
}

impl GitHubSettings {
    pub fn approval_policy(&self) -> crate::github::ApprovalPolicy {
        use crate::github::ApprovalPolicy;
        match self.approval_mode {
            GitHubApprovalMode::AlwaysAsk => ApprovalPolicy::AlwaysAsk,
            GitHubApprovalMode::AskUnlessAllowlisted => ApprovalPolicy::AskUnlessAllowlisted {
                approved: self.allowlist.iter().copied().collect(),
            },
        }
    }
}

/// Voice output preferences (`setup.json` → `voice`).
///
/// Two independent decisions live here:
///
/// - **when** audio is generated: `auto_generate` defaults to `true` (the user
///   builds with the `speak` feature to hear answers, so generation is on by
///   default) and generates the final answer of every turn in the background
///   as soon as it is complete; `false` only generates it on demand (the Speak
///   button / Ctrl+Y);
/// - **how** it sounds: speaker id, speed, language and an optional model
///   directory. The speaker id is the only required choice: the language and
///   the bundle are derived from it whenever they are left empty (see the
///   voice documentation in `docs/voice/README.md`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig {
    /// Generate the final answer automatically at the end of every turn.
    /// On-demand synthesis (Speak / Ctrl+Y) stays available either way.
    #[serde(alias = "enabled")]
    pub auto_generate: bool,
    /// Speaker id of the loaded Kokoro model. The pre-rename `voice` key
    /// is still accepted.
    #[serde(alias = "voice")]
    pub speaker: i32,
    /// Speech pace (`1.0` is natural, larger is faster, smaller is slower).
    /// Invalid persisted values (zero/NaN) fall back to `1.0` via
    /// [`TtsConfig::speed`].
    pub speed: f32,
    /// espeak-ng language for the external phonemizer (`"pt-br"`, `"en-us"`, …).
    ///
    /// Empty derives the language from [`Self::speaker`] through the installed
    /// bundle's published catalog: Portuguese/Spanish/French/Hindi/Italian/
    /// Japanese voices then get their language automatically, while English
    /// and Chinese voices keep the model's own lexicon frontend. A non-empty
    /// value wins, except when it is the speaker's own language and the bundle
    /// has a lexicon for it (`en-us`, `en-gb`, `zh`) - those voices were built
    /// around that lexicon, so it is not swapped for espeak-ng. The TUI picker
    /// writes this field together with `speaker` (empty for lexicon voices).
    pub language: String,
    /// Kokoro bundle directory; empty uses the `speak` default (cache dir or
    /// `MORPHEUS_KOKORO_MODEL_DIR`).
    ///
    /// The speaker id is only meaningful within one bundle: id 42 is `pf_dora`
    /// (Portuguese) in v1.0 and `zf_075` (Chinese) in v1.1. Leave this empty
    /// unless you need a specific bundle; when the recommended v1.1 bundle is
    /// not installed, the v1.0 bundle beside it is used automatically.
    pub model_dir: String,
    /// ONNX Runtime inference threads.
    pub num_threads: i32,
    /// Idle timeout in seconds, or the daemon default when unset.
    pub idle_timeout_secs: Option<u64>,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            auto_generate: true,
            speaker: 0,
            speed: 1.0,
            language: String::new(),
            model_dir: String::new(),
            num_threads: speech::DEFAULT_INFERENCE_THREADS,
            idle_timeout_secs: None,
        }
    }
}

impl TtsConfig {
    fn merge_changes(&self, baseline: &Self, disk: &mut Self) {
        if self.auto_generate != baseline.auto_generate {
            disk.auto_generate = self.auto_generate;
        }
        if self.speaker != baseline.speaker
            || self.language != baseline.language
            || self.model_dir != baseline.model_dir
        {
            disk.speaker = self.speaker;
            disk.language.clone_from(&self.language);
            disk.model_dir.clone_from(&self.model_dir);
        }
        if self.speed != baseline.speed {
            disk.speed = self.speed;
        }
        if self.num_threads != baseline.num_threads {
            disk.num_threads = self.num_threads;
        }
        if self.idle_timeout_secs != baseline.idle_timeout_secs {
            disk.idle_timeout_secs = self.idle_timeout_secs;
        }
    }

    /// Speed clamped to a value the engine accepts (a persisted zero/NaN must
    /// not make every turn fail).
    #[must_use]
    pub fn speed(&self) -> f32 {
        if self.speed > 0.0 && self.speed.is_finite() {
            self.speed
        } else {
            1.0
        }
    }

    /// Toggle the background-generation mode.
    pub fn toggle_auto_generate(&mut self) -> bool {
        self.auto_generate = !self.auto_generate;
        self.auto_generate
    }
}

/// Which agent-loop spinner animation the prompt row plays (`/spinner`).
/// Purely decorative: every style exposes the same surface the loop drives
/// (`new`/`advance`/`set_activity`/`set_mode_color`/`update_theme`/`width`
/// /`render`/`reset`/`is_initialized`), so the choice never changes
/// behavior - only what the user watches while the agent works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SpinnerStyle {
    /// The bass equalizer: bars pulsing on waves + updrafts + floor holds,
    /// topped with a percussive kick beat.
    #[default]
    Bass,
    /// The original Elder-Futhark runic scramble with a two-color gradient.
    Runes,
    /// The opencode Knight-Rider scanner: a bright lead with an alpha-fade
    /// trail sweeping the row back and forth (blocks style).
    Opencode,
    /// The crush scramble: the exact charmbracelet/crush working indicator
    /// (15-column rune band cycling an HCL gradient).
    Crush,
    /// The classic braille wheel (`⠋⠙⠹…`) the in-app busy indicators use.
    Classic,
}

impl SpinnerStyle {
    /// Every style, in dialog display order. Keep in sync with the enum.
    pub const ALL: [SpinnerStyle; 5] = [
        SpinnerStyle::Bass,
        SpinnerStyle::Runes,
        SpinnerStyle::Opencode,
        SpinnerStyle::Crush,
        SpinnerStyle::Classic,
    ];

    /// Stable id persisted in `setup.json` (`appearance.spinner`).
    pub fn id(self) -> &'static str {
        match self {
            SpinnerStyle::Runes => "runes",
            SpinnerStyle::Bass => "bass",
            SpinnerStyle::Opencode => "opencode",
            SpinnerStyle::Crush => "crush",
            SpinnerStyle::Classic => "classic",
        }
    }

    /// Parse a persisted id (or a menu spelling). Unknown → `None`.
    pub fn from_id(id: &str) -> Option<Self> {
        match id.to_lowercase().as_str() {
            "runes" => Some(SpinnerStyle::Runes),
            "bass" => Some(SpinnerStyle::Bass),
            "opencode" => Some(SpinnerStyle::Opencode),
            "crush" => Some(SpinnerStyle::Crush),
            "classic" => Some(SpinnerStyle::Classic),
            _ => None,
        }
    }

    /// Human label shown in the `/spinner` list.
    pub fn label(self) -> &'static str {
        match self {
            SpinnerStyle::Runes => "runes",
            SpinnerStyle::Bass => "bass",
            SpinnerStyle::Opencode => "opencode",
            SpinnerStyle::Crush => "crush",
            SpinnerStyle::Classic => "classic",
        }
    }

    /// One-line description shown next to the label in the `/spinner` list.
    pub fn description(self) -> &'static str {
        match self {
            SpinnerStyle::Runes => "Runic scramble with gradient",
            SpinnerStyle::Bass => "Equalizer bars on a bass beat (default)",
            SpinnerStyle::Opencode => "Knight-Rider scanner sweep (opencode)",
            SpinnerStyle::Crush => "Scrambled band on an HCL gradient (crush)",
            SpinnerStyle::Classic => "Classic braille wheel",
        }
    }
}

/// Theme, bell, and visual preferences.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    /// Selected theme name (empty → registry default).
    pub theme: String,
    /// Ring the terminal bell when the agent loop finishes.
    pub bell_enabled: bool,
    /// `/background` toggle: paint the TUI's base background with the
    /// terminal's own default color (`Color::Reset`) instead of the theme
    /// color. Panels/elements keep their theme colors.
    pub transparent_background: bool,
    /// `/spinner` pick: which agent-loop spinner animation plays above the
    /// prompt. Decorative only - see [`SpinnerStyle`].
    pub spinner: SpinnerStyle,
    /// Terminal wallpaper choice. Empty or `"default"`
    /// uses the embedded artwork; `"off"` removes the wallpaper; any other
    /// value is a path to an image file.
    #[serde(default)]
    pub wallpaper: String,
    /// Legacy desktop alignment, when the desktop also used the terminal image path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallpaper_position: Option<[f32; 2]>,
    /// Legacy desktop setting for a single image.
    #[serde(skip_serializing_if = "Option::is_none")]
    desktop_wallpaper: Option<DesktopWallpaper>,
    /// Desktop wallpaper images in paint order, from back to front.
    #[serde(skip_serializing_if = "Option::is_none")]
    desktop_wallpapers: Option<Vec<DesktopWallpaper>>,
    /// Width (in columns) of the right panel, when the user has dragged its
    /// left edge. `0` (the default) keeps the built-in width.
    #[serde(default)]
    pub right_panel_width: u16,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: String::new(),
            bell_enabled: true,
            transparent_background: false,
            spinner: SpinnerStyle::default(),
            wallpaper: String::new(),
            wallpaper_position: None,
            desktop_wallpaper: None,
            desktop_wallpapers: None,
            right_panel_width: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopWallpaper {
    pub path: PathBuf,
    /// Alignment from the top-left to the bottom-right of the available space.
    pub position: [f32; 2],
    /// Width and height as fractions of the chat viewport after manual resizing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<[f32; 2]>,
    /// Signed base-10 integer stored as text so layer order retains its precision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z_index: Option<String>,
}

impl Appearance {
    pub fn desktop_wallpapers(&self) -> Vec<DesktopWallpaper> {
        if let Some(wallpapers) = &self.desktop_wallpapers {
            return wallpapers.clone();
        }
        if let Some(wallpaper) = &self.desktop_wallpaper {
            return vec![wallpaper.clone()];
        }

        // A saved desktop alignment identifies a choice made by the old GUI.
        match (self.wallpaper.as_str(), self.wallpaper_position) {
            ("" | "default" | "off", _) | (_, None) => Vec::new(),
            (path, Some(position)) => vec![DesktopWallpaper {
                path: path.into(),
                position,
                dimensions: None,
                z_index: None,
            }],
        }
    }

    pub fn set_desktop_wallpapers(&mut self, wallpapers: Vec<DesktopWallpaper>) {
        self.desktop_wallpapers = Some(wallpapers);
        self.desktop_wallpaper = None;
        self.wallpaper_position = None;
    }

    fn merge_changes(&self, baseline: &Self, disk: &mut Self) {
        if self.theme != baseline.theme {
            disk.theme.clone_from(&self.theme);
        }
        if self.bell_enabled != baseline.bell_enabled {
            disk.bell_enabled = self.bell_enabled;
        }
        if self.transparent_background != baseline.transparent_background {
            disk.transparent_background = self.transparent_background;
        }
        if self.spinner != baseline.spinner {
            disk.spinner = self.spinner;
        }
        if self.wallpaper != baseline.wallpaper {
            disk.wallpaper.clone_from(&self.wallpaper);
            disk.wallpaper_position = None;
        }
        if self.desktop_wallpaper != baseline.desktop_wallpaper {
            disk.desktop_wallpaper.clone_from(&self.desktop_wallpaper);
        }
        if self.desktop_wallpapers != baseline.desktop_wallpapers {
            disk.desktop_wallpapers.clone_from(&self.desktop_wallpapers);
        }
        if self.wallpaper_position != baseline.wallpaper_position {
            disk.wallpaper_position = self.wallpaper_position;
        }
        if self.right_panel_width != baseline.right_panel_width {
            disk.right_panel_width = self.right_panel_width;
        }
    }
}

/// Tool-call mode, disabled tool set and the scope the disabled set applies
/// to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Tools {
    /// `"native"` or `"inline"`.
    pub tool_call_mode: String,
    /// Tool names the user has disabled (hidden from the model). Applies to
    /// the scope selected by [`Tools::scope`] - the global `setup.json` when
    /// `"global"`, or the per-project `.morpheus-tools.json` in the cwd otherwise.
    pub disabled: Vec<String>,
    /// Which scope `disabled` is persisted to. Default `"project"`: every
    /// new environment starts with its own tool set, so one project's
    /// blocklist never leaks into another. `"global"` restores the old
    /// setup.json-wide behavior.
    pub scope: String,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            tool_call_mode: "native".to_string(),
            disabled: Vec::new(),
            scope: "project".to_string(),
        }
    }
}

impl Tools {
    /// Whether the disabled-tool set is shared across every project
    /// (`"global"`) or per-cwd (any other value, defaulting to project).
    #[must_use]
    pub fn is_global(&self) -> bool {
        self.scope == "global"
    }
}

/// Model routing / fallback chain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Routing {
    /// Ordered fallback entries (provider, model). Empty until the user
    /// configures the chain in Router Settings.
    pub fallbacks: Vec<FallbackEntry>,
    /// Ordered correction candidates. Entries may be a direct REST model or
    /// an external ACP agent; their stored order is the correction fallback
    /// order without any provider/agent priority.
    pub fallback_prompt_corrector: Vec<PromptCorrectorFallback>,
    /// Explicit summarization chain. Empty uses the active agent model only.
    pub summarization_models: Vec<FallbackEntry>,
}

impl Default for Routing {
    fn default() -> Self {
        Self {
            summarization_models: Vec::new(),
            fallback_prompt_corrector: Vec::new(),
            fallbacks: Vec::new(),
        }
    }
}

/// A single provider+model pair in the fallback chain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FallbackEntry {
    pub provider: String,
    pub model: String,
}

/// A correction candidate in the exact order chosen in Router Settings.
///
/// The tagged representation keeps provider-backed requests and ACP CLI
/// turns unambiguous in `setup.json` while allowing both kinds to share one
/// ordered chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PromptCorrectorFallback {
    Model { provider: String, model: String },
    Acp { agent: String },
}

/// The last model the user selected, restored for NEW sessions
/// (global model persistence).
///
/// The whole struct represents a single selection slot: every time the user
/// picks a model, `model` is overwritten with the new choice, `provider` with
/// the provider that serves it, and `reasoning` with its reasoning effort.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Model {
    /// Provider name of the last selected model (empty when the selection is
    /// `auto` - the fallback chain routes there).
    pub provider: String,
    /// Model id of the last selected model. Empty → no global selection yet.
    pub model: String,
    /// Reasoning effort for the last selected model (`None` = model default).
    pub reasoning: Option<String>,
}

/// The last agent mode the user selected (Build/Ask/Yolo/Command),
/// restored for NEW sessions (global mode persistence) - the app starts in
/// the mode the user most likely wants to use again. Empty: fall back to
/// the `Build` default.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Mode {
    /// Lowercase name of the last selected agent mode ("build", "ask",
    /// "yolo", "command", "manager"). Empty → no global selection yet.
    pub mode: String,
}

// Cache

/// Prompt-cache preferences.
///
/// The duration is the user's WISH in minutes; the connector layer maps it
/// onto the closest value the target API actually supports (Anthropic only
/// accepts 5m/1h TTLs; OpenAI only the 24h retention), so an arbitrary
/// choice can never produce a rejected request. `0` = provider default.
/// These are per-profile trade-offs (a longer-lived cache costs more per
/// write and only pays off for certain usage patterns), so they are user
/// settings chosen in the Settings screen rather than fixed behavior.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Cache {
    /// Anthropic prompt-cache TTL wish, in minutes (`0` = the 5-minute
    /// default; any value above 5 maps onto the 1h TTL).
    pub anthropic_ttl_min: u32,
    /// OpenAI prompt-cache retention wish, in minutes (`0` = the
    /// model-dependent default; any value above 0 maps onto the 24h
    /// retention).
    pub openai_retention_min: u32,
}

/// Parse a user-entered cache duration into minutes: `45`, `45m`, `1h`,
/// `1h30m`, `90 m` (case-insensitive; a bare number means minutes).
/// `""`, `"0"` and `"default"` mean the provider default (`None`).
pub fn parse_cache_duration(input: &str) -> Result<Option<u32>, String> {
    const INVALID: &str =
        "Invalid duration. Use minutes or hours, e.g. 30m, 1h, 1h30m - or \"default\".";
    let s = input.trim().to_lowercase();
    if s.is_empty() || s == "default" {
        return Ok(None);
    }
    let mut total: u32 = 0;
    let mut num = String::new();
    for ch in s.chars() {
        match ch {
            '0'..='9' => num.push(ch),
            'm' => {
                total = total.saturating_add(parse_duration_segment(&mut num, 1, INVALID)?);
            }
            'h' => {
                total = total.saturating_add(parse_duration_segment(&mut num, 60, INVALID)?);
            }
            ' ' => {}
            _ => return Err(INVALID.to_string()),
        }
    }
    // A trailing bare number means minutes ("45" == "45m").
    if !num.is_empty() {
        total = total.saturating_add(parse_duration_segment(&mut num, 1, INVALID)?);
    }
    if total > 24 * 60 {
        return Err("Maximum cache duration is 24h.".to_string());
    }
    Ok(Some(total))
}

/// Consume the accumulated digits as `value × multiplier` minutes.
fn parse_duration_segment(num: &mut String, multiplier: u32, invalid: &str) -> Result<u32, String> {
    let value: u32 = num.parse().map_err(|_| invalid.to_string())?;
    num.clear();
    Ok(value.saturating_mul(multiplier))
}

/// Human rendering of a duration in minutes: `0` → "default", whole hours →
/// "1h", sub-hour → "45m", mixed → "1h30m".
pub fn format_cache_duration(min: u32) -> String {
    if min == 0 {
        "default".to_string()
    } else if min.is_multiple_of(60) {
        format!("{}h", min / 60)
    } else if min < 60 {
        format!("{min}m")
    } else {
        format!("{}h{:02}m", min / 60, min % 60)
    }
}

// Decision

/// Decision-model configuration (`setup.json` → `model_decision`; the
/// legacy section name "checkup" still deserializes via the alias on
/// `Setup`).
///
/// The section names the DOMAIN, not the technology: the ONNX runtime is
/// gated by the build feature (`onnx`), while this schema stays
/// backend-agnostic. What belongs to the **resident model** (checkpoint
/// identity) lives at the section root; what belongs to an **audited
/// decision** (enable, confidence floor) lives in a sub-key named after the
/// decision domain - every future audited decision becomes a sibling of
/// `termination`, never a rename of existing config.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DecisionConfig {
    /// The resident decision model: one checkpoint identity shared by the
    /// whole app. Its `kind` strings are exactly the names
    /// `ModelKind::name()` publishes (`english` / `multilingual` /
    /// `typed-decisions`) plus `custom` - no translation map.
    pub model: DecisionModel,
    /// The agent-loop termination audit (the current audited decision).
    pub termination: TerminationDecision,
    /// The hub mirror the weights installer downloads from. THE single
    /// application-level default for the mirror repo id: the `morpheus-onnx`
    /// crate carries no repo default - every install resolves this value
    /// (env override `MORPHEUS_ONNX_HUB_REPO` wins over the config).
    pub hub: DecisionHub,
}

/// The weights mirror configuration (`setup.json` → `model_decision.hub`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DecisionHub {
    /// The mirror repo id (`Zaluski/laya-onnx` by default). The ONLY place
    /// in the app this value lives as a default - never in the library.
    pub repo: String,
    /// The repo id the recorded pin belongs to. A pin is meaningful ONLY
    /// against the repo it resolved from - a mirror-A SHA applied to a
    /// mirror-B request 404s and silently disables the audit. Empty means
    /// no pin (or a pre-repo-scoping pin, which [`Self::pin_for`] then
    /// ignores, forcing one fresh verified install under the current
    /// mirror).
    pub pinned_repo: String,
    /// The commit SHA the mirror resolved to on its first install. Empty
    /// (the default) resolves the mirror's current revision on the first
    /// install and pins THAT; a non-empty value forces the pin - but only
    /// when [`Self::pinned_repo`] matches the effective repo.
    pub pinned_revision: String,
}

impl Default for DecisionHub {
    fn default() -> Self {
        Self {
            // The application-level default mirror. Overridable per config
            // (an org mirror) and per environment (`MORPHEUS_ONNX_HUB_REPO`).
            repo: "Zaluski/laya-onnx".to_string(),
            pinned_repo: String::new(),
            pinned_revision: String::new(),
        }
    }
}

impl DecisionHub {
    /// The effective repo id: the env override wins over the config value,
    /// mirroring how the other env-backed knobs behave.
    pub fn effective_repo(&self) -> String {
        match std::env::var("MORPHEUS_ONNX_HUB_REPO") {
            Ok(repo) if !repo.trim().is_empty() => repo.trim().to_string(),
            _ => self.repo.clone(),
        }
    }

    /// The revision pin valid for `repo`: the recorded SHA only when it was
    /// resolved FROM that same repo. A pin from another mirror never
    /// applies - and a legacy config (pin recorded before
    /// `pinned_repo` existed) is treated as unpinned, so the next install
    /// re-resolves and re-records a properly scoped pin.
    pub fn pin_for(&self, repo: &str) -> Option<String> {
        let pinned = self.pinned_revision.trim();
        if pinned.is_empty() || self.pinned_repo != repo {
            return None;
        }
        Some(pinned.to_string())
    }
}

/// The resident model's checkpoint identity - a kind-discriminated schema
/// mapping 1:1 to `morpheus_onnx::ModelKind` (named variants + `Custom`), so a
/// new model family becomes a new `kind` without a config migration.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionModel {
    /// The English root checkpoint (`ModelKind::English`).
    #[default]
    English,
    /// The multilingual checkpoint (`ModelKind::Multilingual`).
    Multilingual,
    /// The typed-decisions checkpoint (`ModelKind::TypedDecisions`).
    TypedDecisions,
    /// A raw hub repo id, a bundled `(repo, subfolder)` checkpoint, or a
    /// local checkpoint directory (`ModelKind::Custom`).
    Custom {
        /// The repo id or local path.
        repo: String,
        /// One checkpoint out of a bundling repo.
        subfolder: Option<String>,
    },
}

impl DecisionModel {
    /// The kind name `ModelKind::name()` publishes for the named variants;
    /// a `Custom` checkpoint renders as its repo id. The Settings rows
    /// (toggle value and model picker) display exactly this.
    pub fn kind_name(&self) -> &str {
        match self {
            Self::English => "english",
            Self::Multilingual => "multilingual",
            Self::TypedDecisions => "typed-decisions",
            Self::Custom { repo, .. } => repo,
        }
    }

    /// The checkpoint's display name or the repository ID of a custom model.
    pub fn display_name(&self) -> &str {
        match self {
            Self::English => "Laya",
            Self::Multilingual => "Laya-Multilingual",
            Self::TypedDecisions => "Laya-Typed-Decisions",
            Self::Custom { repo, .. } => repo,
        }
    }
}

/// The agent-loop termination audit config: whether the decision model
/// reviews ambiguous stops, and how confident a "not finished" verdict must
/// be before it vetoes the loop's end.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminationDecision {
    /// Default-ON (opt-out): the audit runs unless explicitly disabled -
    /// flipping `enabled` back to `false` (or deleting the section from
    /// setup.json) restores the unaudited loop.
    pub enabled: bool,
    /// Consumer floor for the calibrated `answer_confidence`: a
    /// `NotTerminated` verdict only continues the loop at or above it.
    /// The 0.75 default is the measured optimum edge of the
    /// confidence-floor sweep over the loop-termination corpus
    /// (`confidence_floor_sweep` in
    /// crates/morpheus-onnx/tests/eval/loop_termination.rs): it keeps the
    /// sweep's best score (23/24 correct) on the zero-false-continue
    /// edge - no legitimate ending is vetoed, the single error is one
    /// missed stop. Lower floors trade that for false continues
    /// (0.70 → 1, 0.60 → 3); 0.80+ starts missing real stops in bulk
    /// (5 at 0.80, 7 at 0.85).
    pub min_confidence: f64,
}

impl Default for TerminationDecision {
    fn default() -> Self {
        Self {
            enabled: true,
            min_confidence: 0.75,
        }
    }
}

// Skills

/// Skill-discovery configuration (Settings screen → Skill directories).
///
/// `dirs` is the user-editable list of source directories; when it is empty
/// the harness falls back to the `~/.skills` default. Each listed directory
/// holds one subdirectory per skill (a skill is a directory containing a
/// `SKILL.md`). Missing directories are skipped silently, so a default path
/// that does not exist is never an error.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SkillsConfig {
    /// Source directories, in priority order (first source wins on name
    /// collision). Tilde (`~`) prefixes are expanded at resolve time
    /// (`resolved_dirs` / `to_skills`). Entries must not contain `:` -
    /// the Settings dialog joins/splits the list on it.
    pub dirs: Vec<String>,
    /// Scan each directory recursively (skills at any depth) instead of
    /// only the immediate subdirectories.
    pub recursive: bool,
    /// Glob-style name exclusions (e.g. `"deprecated-*"`). Empty: keep all.
    pub ignore: Vec<String>,
    /// Allowlist of exact skill names. Empty: everything passes.
    pub include: Vec<String>,
}

/// Who may use the agent over WhatsApp (`setup.json` → `whatsapp`).
///
/// The section is a plain allowlist, one field per origin kind, so a new
/// rule is a new field rather than a new mechanism. The default is the most
/// restrictive one: only the account's own "Message yourself" chat reaches
/// the agent, and no contact or group does until it is named here.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WhatsAppConfig {
    /// Answer messages the account sends to its own chat (the self-chat).
    pub self_chat: bool,
    /// Show “typing…” while an agent works in chats without a `/human`
    /// preference. Off by default. The self-chat skips the indicator.
    pub humanize: bool,
    /// Direct-chat contacts allowed to use the agent. An entry is a phone
    /// number in international format or an account id (LID included); the
    /// `@server` suffix, spaces, `+` and punctuation are ignored, so
    /// `5511912345678` and `+55 (11) 91234-5678` both match the same chat.
    /// A disabled entry stays saved but grants nothing.
    pub contacts: Vec<WhatsAppEntry>,
    /// Groups allowed to use the agent: the group id (`120363…@g.us`) or
    /// just its digits. A disabled entry stays saved but grants nothing.
    pub groups: Vec<WhatsAppEntry>,
}

/// One allowlisted WhatsApp origin (`setup.json` → `whatsapp.contacts` /
/// `whatsapp.groups`).
///
/// Persisted as `{ "id": …, "enabled": … }`, the same shape the MCP, ACP
/// and provider lists use. A bare string - the pre-toggle form - still loads
/// as an ENABLED entry, so an old setup file keeps granting exactly what it
/// granted before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "WhatsAppEntryRepr", into = "WhatsAppEntryRepr")]
pub struct WhatsAppEntry {
    /// The address exactly as the user wrote it (a phone number, a LID or a
    /// group id).
    pub id: String,
    /// Whether this entry grants access to the agent.
    pub enabled: bool,
}

impl WhatsAppEntry {
    /// An ENABLED entry for `id` (new items are allowed until turned off).
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            enabled: true,
        }
    }
}

/// Wire shape of [`WhatsAppEntry`]: an object carries the toggle, a bare
/// string is the legacy (always enabled) form.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum WhatsAppEntryRepr {
    Id(String),
    Toggled {
        id: String,
        #[serde(default = "enabled_by_default")]
        enabled: bool,
    },
}

fn enabled_by_default() -> bool {
    true
}

impl From<WhatsAppEntryRepr> for WhatsAppEntry {
    fn from(repr: WhatsAppEntryRepr) -> Self {
        match repr {
            WhatsAppEntryRepr::Id(id) => Self::new(id),
            WhatsAppEntryRepr::Toggled { id, enabled } => Self { id, enabled },
        }
    }
}

impl From<WhatsAppEntry> for WhatsAppEntryRepr {
    fn from(entry: WhatsAppEntry) -> Self {
        Self::Toggled {
            id: entry.id,
            enabled: entry.enabled,
        }
    }
}

impl Default for WhatsAppConfig {
    fn default() -> Self {
        Self {
            self_chat: true,
            humanize: false,
            contacts: Vec::new(),
            groups: Vec::new(),
        }
    }
}

/// One user-registered ACP sub-agent harness (Settings → Integrations →
/// ACP agents; `setup.json` → `acp_agents`). The name is what the model
/// sees in the `subagent_call` tool's agent enum; the launch command uses
/// the ACP registry's own `command args…` convention, so a registered line
/// behaves exactly like a built-in entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpAgentEntry {
    /// Public agent name used by the LLM in `subagent_call`. Must be a
    /// single word (it keys the tool enum) and must not shadow a built-in.
    pub name: String,
    /// Launch command, `command args…` (e.g. `my-agent --acp`).
    pub command: String,
}

/// Transport override for the native OpenCode/Kilo server path
/// (`setup.json` → `native_transport`). Empty (the default) keeps the native
/// transport; `"acp"` forces the generic ACP transport for that agent. An
/// environment variable (`MORPHEUS_OPENCODE_TRANSPORT` /
/// `MORPHEUS_KILO_TRANSPORT`) always wins over these values.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NativeTransport {
    /// Force the generic ACP transport for OpenCode (`"acp"`); empty keeps
    /// the native server path.
    #[serde(default)]
    pub opencode: String,
    /// Force the generic ACP transport for Kilo (`"acp"`); empty keeps the
    /// native server path.
    #[serde(default)]
    pub kilo: String,
}

impl NativeTransport {
    #[must_use]
    pub fn overrides(&self) -> morpheus_agents::opencode::TransportOverrides {
        morpheus_agents::opencode::TransportOverrides {
            opencode_acp: self.opencode.trim().eq_ignore_ascii_case("acp"),
            kilo_acp: self.kilo.trim().eq_ignore_ascii_case("acp"),
        }
    }

    /// Register the persisted choices. The agent crate resolves environment overrides.
    pub fn apply(&self) {
        morpheus_agents::opencode::configure_transports(self.overrides());
    }
}

/// One user-registered LLM provider endpoint (Settings → Integrations →
/// Custom providers; `setup.json` → `custom_providers`). The same
/// declarative shape Goose's custom providers use: a display name, the
/// endpoint's base URL, and the API family the endpoint speaks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomProviderEntry {
    /// Public provider name the user picks in the model picker. Must be a
    /// single word and must not shadow a built-in registry name.
    pub name: String,
    /// The endpoint's base URL (e.g. `https://api.company.com/v1`).
    pub base_url: String,
    /// Which wire protocol the endpoint speaks. Serialized as a stable
    /// string; unknown values from a newer config round-trip to an error
    /// surfaced to the user rather than silently rerouting the traffic.
    pub family: CustomProviderFamily,
}

/// The API family of a user-registered provider endpoint. Only
/// OpenAI-compatible endpoints are accepted today; the enum exists so the
/// persisted schema and every match site are already family-aware - adding
/// a family later is one variant plus its connector arm, not a
/// restructure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CustomProviderFamily {
    /// OpenAI Chat Completions wire format (`/chat/completions` under the
    /// base URL) - the family most gateways, proxies and local servers
    /// speak (Groq, OpenRouter, vLLM, LiteLLM, …).
    #[default]
    OpenAiCompatible,
}

impl CustomProviderFamily {
    /// The wire label the user types in the registration form and reads in
    /// the settings list (the serde representation, kept in one place).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai-compatible",
        }
    }

    /// The connector dispatch tag for this family. The round-trip is total
    /// today; a new variant without a mapping fails the registration with
    /// a clear error instead of silently rerouting the traffic.
    #[must_use]
    pub fn sdk_family(self) -> aiface::connector::Family {
        match self {
            Self::OpenAiCompatible => aiface::connector::Family::OpenAICompatible,
        }
    }
}

impl SkillsConfig {
    /// The default source directory (`~/.skills`).
    #[must_use]
    pub fn default_dir() -> String {
        "~/.skills".to_string()
    }

    /// The effective source directories: the user's list when non-empty,
    /// otherwise the `~/.skills` default. Tilde prefixes are expanded
    /// against `$HOME`; entries that still start with `~` (no resolvable
    /// home) are dropped.
    #[must_use]
    pub fn resolved_dirs(&self) -> Vec<String> {
        // morpheus_tools::skills::home_dir normalizes MSYS-style HOME values
        // ("/c/Users/..." from Git Bash) that native fs calls cannot
        // resolve on Windows, falling back to USERPROFILE.
        self.resolved_dirs_with(morpheus_tools::skills::home_dir().as_deref())
    }

    /// [`Self::resolved_dirs`] with the home directory injected (pure -
    /// the testable core, no environment access).
    #[must_use]
    pub fn resolved_dirs_with(&self, home: Option<&str>) -> Vec<String> {
        let dirs = if self.dirs.is_empty() {
            vec![Self::default_dir()]
        } else {
            self.dirs.clone()
        };
        dirs.into_iter()
            .filter_map(|d| expand_tilde_with(&d, home))
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .collect()
    }

    /// Build the skills wrapper for the harness: directory sources from
    /// [`Self::resolved_dirs`] (existing directories only - discovery is a
    /// hard error for unreadable sources, so a missing path is skipped),
    /// plus the recursion and name filters.
    ///
    /// The Vercel `skills` CLI (`npx skills add`) stores canonical copies in
    /// `.agents/skills`. Its global directory (`~/.agents/skills`) and the
    /// project directory under the current workspace (`<cwd>/.agents/skills`)
    /// are appended after the configured/default sources when they exist.
    #[must_use]
    pub fn to_skills(&self) -> morpheus_tools::skills::Skills {
        self.to_skills_in("")
    }

    /// [`Self::to_skills`] with the workspace directory injected so project
    /// skills installed by the Vercel CLI are discovered too.
    #[must_use]
    pub fn to_skills_in(&self, cwd: &str) -> morpheus_tools::skills::Skills {
        use morpheus_tools::skills::{SkillSource, normalize_shell_path};
        let mut dirs = self.resolved_dirs();
        if let Some(home) = morpheus_tools::skills::home_dir() {
            let global = format!("{home}/.agents/skills");
            if std::path::Path::new(&global).is_dir() {
                dirs.push(global);
            }
        }
        if !cwd.is_empty() {
            let project = std::path::Path::new(cwd).join(".agents/skills");
            if project.is_dir() {
                dirs.push(project.to_string_lossy().into_owned());
            }
        }
        let mut seen = std::collections::HashSet::new();
        let sources: Vec<SkillSource> = dirs
            .into_iter()
            // Normalize before the existence probe: an MSYS-spelled entry
            // ("/c/...") would fail `is_dir` natively on Windows and be
            // silently dropped.
            .map(|d| normalize_shell_path(&d))
            .filter(|native| std::path::Path::new(native).is_dir())
            .filter(|native| seen.insert(native.clone()))
            .map(|native| SkillSource::Directory { path: native })
            .collect();
        morpheus_tools::skills::Skills::new()
            .recursive(self.recursive)
            .ignore(self.ignore.clone())
            .include(self.include.clone())
            .sources(sources)
    }
}

/// Expand a leading `~` (alone or followed by `/`) to the given home
/// directory. Returns `None` when the path starts with `~` but `home` is
/// `None` - the caller drops such entries instead of passing a literal
/// `~/...` path to the filesystem.
fn expand_tilde_with(path: &str, home: Option<&str>) -> Option<String> {
    // An empty HOME is no home: expanding against it would produce
    // root-anchored garbage ("/x", "/.skills").
    let home = home.filter(|h| !h.is_empty());
    if path == "~" {
        return home.map(String::from);
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home.map(|h| format!("{h}/{rest}"));
    }
    Some(path.to_string())
}

// Providers

/// Local model server endpoints configured through the ADD Provider screen.
/// Stored per provider name; used to override the registry's default
/// `localhost` port when building connectors.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Providers {
    /// Map of local provider name → endpoint configuration.
    pub local: std::collections::HashMap<String, LocalEndpoint>,
}

/// A single local provider endpoint (`http://host:port`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalEndpoint {
    pub base_url: String,
}

// Hooks

/// A single hook configuration entry (stored in setup.json).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookEntry {
    /// Friendly display name (falls back to command when empty).
    #[serde(default)]
    pub name: String,
    /// Regex pattern tested against the tool name. Empty = match all.
    #[serde(default)]
    pub matcher: String,
    /// Shell command to execute.
    pub command: String,
    /// Timeout in seconds (default 30).
    #[serde(default)]
    pub timeout: Option<u64>,
}

/// Hook lifecycle configuration: one toggle + entry list per event.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Hooks {
    /// Switch for PreToolUse hooks (on unless the user turns it off).
    ///
    /// `alias = "enabled"` keeps pre-split setups loading: their single
    /// legacy master switch now drives PreToolUse only. Without the alias,
    /// the old `"enabled": <bool>` key would fall into the flattened events
    /// map and reject the whole document.
    #[serde(default = "default_true", alias = "enabled")]
    pub pre_tool_use_enabled: bool,
    /// Switch for PostToolUse hooks (on unless the user turns it off).
    #[serde(default = "default_true")]
    pub post_tool_use_enabled: bool,
    /// Hook configs keyed by event name (e.g. "PreToolUse").
    #[serde(flatten)]
    pub events: std::collections::HashMap<String, Vec<HookEntry>>,
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            pre_tool_use_enabled: true,
            post_tool_use_enabled: true,
            events: std::collections::HashMap::new(),
        }
    }
}

impl Hooks {
    /// Whether the given event's hooks are switched on. Unknown events
    /// default to on so new sections work without schema changes.
    pub fn is_event_enabled(&self, event: &str) -> bool {
        match event {
            "PreToolUse" => self.pre_tool_use_enabled,
            "PostToolUse" => self.post_tool_use_enabled,
            _ => true,
        }
    }
}

/// Serde default for boolean switches that start enabled.
fn default_true() -> bool {
    true
}

// Persistence

/// Resolve the config directory path (`~/.config/morpheus/`).
///
/// `MORPHEUS_CONFIG_DIR` overrides the location when set - the test harness
/// uses this because `directories::ProjectDirs` resolves through the
/// platform's known-folders API (on Windows: `APPDATA`/`LOCALAPPDATA`),
/// which IGNORES the `$HOME` redirect that `isolate_home()` performs. A
/// plain `$HOME` override cannot isolate the config on Windows; an explicit
/// path override can.
fn config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("MORPHEUS_CONFIG_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    let proj = ProjectDirs::from("", "", "morpheus")
        .expect("could not determine project directories (is $HOME set?)");
    proj.config_dir().to_path_buf()
}

/// Resolve the data directory path (`~/.local/share/morpheus/` on Unix).
///
/// `MORPHEUS_DATA_DIR` overrides the location when set - same rationale as
/// [`config_dir`]'s `MORPHEUS_CONFIG_DIR` override. Public: the TUI's session
/// store and usage cache resolve their storage roots through it.
pub fn data_dir_override() -> PathBuf {
    if let Ok(dir) = std::env::var("MORPHEUS_DATA_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    let proj = ProjectDirs::from("", "", "morpheus")
        .expect("could not determine project directories (is $HOME set?)");
    proj.data_dir().to_path_buf()
}

/// [`config_dir`] for callers outside this module (`morpheus paths`): the
/// override is honored exactly like the data directory's.
pub fn config_dir_override() -> PathBuf {
    config_dir()
}

/// Full path to `setup.json`.
fn setup_path() -> PathBuf {
    config_dir().join("setup.json")
}

/// Try to acquire the exclusive cross-process lock guarding `setup.json`.
///
/// Kernel-managed (`flock` via the standard library - the same mechanism the
/// session store uses): released on drop AND automatically when the holder
/// dies, so a crashed process can never wedge the config. The lock file is
/// a sibling (`setup.json.lock`) and is left on disk after release: removing
/// it would race with a foreign holder.
///
/// On contention the call polls until the wait window expires, then gives
/// up with `None` (the caller skips the write rather than blocking the UI).
fn acquire_config_lock(path: &Path, wait: Duration) -> Option<std::fs::File> {
    let lock_path = path.with_extension("json.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok()?;
    const POLL: Duration = Duration::from_millis(25);
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(POLL);
            }
            Err(std::fs::TryLockError::WouldBlock) => return None,
            Err(std::fs::TryLockError::Error(_)) => return None,
        }
    }
}

/// True when two serde section values differ. Serialization-based because
/// the section structs are generated data carriers with no `PartialEq`;
/// an empty diff means "untouched" for the save-time merge.
fn section_differs<T: Serialize>(current: &T, baseline: &T) -> bool {
    let (Ok(a), Ok(b)) = (
        serde_json::to_value(current),
        serde_json::to_value(baseline),
    ) else {
        // Unserializable section (cannot happen for the schema types): treat
        // as changed so local state wins instead of being dropped.
        return true;
    };
    a != b
}

/// Held exclusive lock over `setup.json` and its credential transactions.
///
/// Acquire with [`Setup::acquire_lock`] and pass it to
/// [`Setup::save_locked`]; the lock is released on drop.
pub struct SetupLock {
    _file: std::fs::File,
}

impl Setup {
    /// Acquire the same cross-process lock [`Setup::save`] takes, for a
    /// transaction that must also update keyring credentials before commit.
    #[must_use]
    pub fn acquire_lock(&self) -> Option<SetupLock> {
        let path = setup_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        acquire_config_lock(&path, self.lock_wait).map(|file| SetupLock { _file: file })
    }

    /// Load from disk. Returns defaults when the file is missing.
    ///
    /// Resilient to corruption: an unparsable file is NOT reset silently -
    /// it is quarantined to `setup.json.corrupt-<epoch-ms>` beside the
    /// original (nothing is ever lost, and the cause stays visible) and
    /// defaults are returned with a logged warning. The old behavior
    /// (`unwrap_or_default`) made a truncated JSON look like "the user
    /// never configured anything", hiding the real cause.
    ///
    /// The raw file text is also kept as this instance's merge baseline for
    /// [`Setup::save`]: with several morpheus processes sharing one config
    /// file, a save must be able to tell what changed on disk since this
    /// process last read or wrote it.
    pub fn load() -> Self {
        let path = setup_path();
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            // Missing file: defaults and no baseline - a later save
            // overwrites wholesale, which is correct (nothing to merge with).
            Err(_) => return Self::default(),
        };
        match serde_json::from_str::<Self>(&content) {
            Ok(mut setup) => {
                setup.disk_snapshot = Some(content);
                setup
            }
            Err(error) => {
                let epoch_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                // The pid suffix keeps two processes quarantining in the
                // same millisecond from clobbering each other's backup.
                let quarantine =
                    path.with_extension(format!("json.corrupt-{epoch_ms}-{}", std::process::id()));
                match std::fs::rename(&path, &quarantine) {
                    Ok(()) => log::warn!(
                        "setup.json is corrupt ({error}); quarantined to {} and defaults apply",
                        quarantine.display()
                    ),
                    Err(rename_error) => log::warn!(
                        "setup.json is corrupt ({error}) and could not be quarantined \
                         ({rename_error}); defaults apply"
                    ),
                }
                Self::default()
            }
        }
    }

    /// Persist to disk, creating the config directory if needed.
    ///
    /// Cross-process safe (the old save was neither, which is how two morpheus
    /// processes erased each other's settings):
    ///
    /// - the whole read-decide-write window holds an exclusive advisory
    ///   lock on `setup.json.lock` (same flock mechanism as the session
    ///   store), so two saves never interleave;
    /// - sections this process did NOT touch are carried over from the disk
    ///   content - a concurrent process's change survives this save instead
    ///   of being clobbered by a stale in-memory copy;
    /// - the write lands in a sibling temp file and is atomically renamed
    ///   over the target, so a reader (or a crash mid-write) never sees a
    ///   half-written JSON - the corruption that used to reset every
    ///   setting on the next launch.
    ///
    /// When the lock cannot be taken within the wait window the write is
    /// skipped (`false` return): the change stays in memory and the next
    /// save persists it. Skipping beats blocking the UI thread behind a
    /// stuck holder - the same trade-off the session store makes for its
    /// write jobs. The wait itself is kept short (250ms): saves are
    /// millisecond-scale, so any longer contention is a stuck holder, and
    /// this method runs on the UI thread.
    ///
    /// Returns `true` when the merged state was persisted; `false` when the
    /// write was skipped (lock unavailable) or the file could not be
    /// written - the change stays in memory for the next save either way,
    /// and the reason is always logged.
    pub fn save(&mut self) -> bool {
        let path = setup_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let Some(_lock) = acquire_config_lock(&path, self.lock_wait) else {
            log::warn!(
                "setup.json is locked by another process; the change stays in memory \
                 and will be saved on the next change"
            );
            return false;
        };
        self.save_held(&path)
    }

    /// Persist using a lock already acquired by [`Setup::acquire_lock`]. The
    /// caller must hold the lock across any credential update that accompanies
    /// this save.
    pub fn save_locked(&mut self, _lock: &SetupLock) -> bool {
        let path = setup_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        self.save_held(&path)
    }

    fn save_held(&mut self, path: &Path) -> bool {
        // Baseline: the content this process last loaded or wrote. Sections
        // equal to it are "untouched by us" and follow the disk; sections
        // that differ carry this process's change.
        let baseline: Self = self
            .disk_snapshot
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default();
        // Disk now: whatever other processes wrote since our baseline.
        let merged = match std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
        {
            Some(disk) => self.merged_over(&baseline, disk),
            // Absent or unparsable disk file: the in-memory state is the
            // only trustworthy source. (A corrupt file was already
            // quarantined at load; one corrupted out-of-band gets the same
            // treatment on the next load.)
            None => {
                log::warn!(
                    "setup.json on disk is missing or unreadable; rewriting it from this process's settings"
                );
                self.clone()
            }
        };
        if self.stations != baseline.stations
            && let Err(error) = merged.stations.validate()
        {
            log::warn!("could not save station preferences: {error}");
            return false;
        }
        let Ok(json) = serde_json::to_string_pretty(&merged) else {
            log::warn!("setup.json could not be serialized; the change stays in memory");
            return false;
        };
        // Atomic replace: write the sibling temp file fully (fsync'd), then
        // rename it over the target. `rename` replaces the destination
        // atomically on Unix AND Windows (MOVEFILE_REPLACE_EXISTING).
        let tmp = path.with_extension("json.tmp");
        let written = std::fs::File::create(&tmp).ok().and_then(|mut file| {
            file.write_all(json.as_bytes()).ok()?;
            file.sync_all().ok()?;
            Some(())
        });
        match written {
            Some(()) if std::fs::rename(&tmp, &path).is_ok() => {
                // The baseline moves to exactly what this write produced, so
                // the NEXT save compares against it - a value reverted back
                // to a pre-session state still registers as a change.
                self.appearance = merged.appearance;
                self.stations = merged.stations;
                self.github = merged.github;
                self.stt = merged.stt;
                self.tts = merged.tts;
                self.disk_snapshot = Some(json);
                true
            }
            _ => {
                log::warn!(
                    "failed to persist setup.json; the change stays in memory \
                     and will be saved on the next change"
                );
                let _ = std::fs::remove_file(&tmp);
                false
            }
        }
    }

    /// Merge policy for [`Setup::save`]: a section this process CHANGED
    /// since its baseline keeps this process's value (the user's latest
    /// action wins); an untouched section adopts the disk's value, so a
    /// concurrent process's change survives. When both sides changed the
    /// same section, ours wins - a true conflict is unavoidable, and the
    /// local user's intent is the one they can see and react to.
    fn merged_over(&self, baseline: &Self, disk: Self) -> Self {
        let mut merged = disk;
        self.appearance
            .merge_changes(&baseline.appearance, &mut merged.appearance);
        if section_differs(&self.tools, &baseline.tools) {
            merged.tools = self.tools.clone();
        }
        if section_differs(&self.routing, &baseline.routing) {
            merged.routing = self.routing.clone();
        }
        if self.stations.default != baseline.stations.default {
            merged.stations.default.clone_from(&self.stations.default);
        }
        if self.stations.remote != baseline.stations.remote {
            merged.stations.remote.clone_from(&self.stations.remote);
        }
        if section_differs(&self.hooks, &baseline.hooks) {
            merged.hooks = self.hooks.clone();
        }
        if section_differs(&self.providers, &baseline.providers) {
            merged.providers = self.providers.clone();
        }
        if section_differs(&self.model, &baseline.model) {
            merged.model = self.model.clone();
        }
        if section_differs(&self.mode, &baseline.mode) {
            merged.mode = self.mode.clone();
        }
        if section_differs(&self.cache, &baseline.cache) {
            merged.cache = self.cache.clone();
        }
        if section_differs(&self.skills, &baseline.skills) {
            merged.skills = self.skills.clone();
        }
        if section_differs(&self.whatsapp, &baseline.whatsapp) {
            merged.whatsapp = self.whatsapp.clone();
        }
        // Editing the repository or mode in a stale process must not
        // undo allowlist revocations saved by another process.
        if self.github.repository != baseline.github.repository {
            merged.github.repository.clone_from(&self.github.repository);
        }
        if self.github.approval_mode != baseline.github.approval_mode {
            merged.github.approval_mode = self.github.approval_mode;
        }
        self.github
            .delegation
            .merge_changes(&baseline.github.delegation, &mut merged.github.delegation);
        if self.github.allowlist != baseline.github.allowlist {
            if merged.github.allowlist == baseline.github.allowlist {
                merged.github.allowlist.clone_from(&self.github.allowlist);
            } else {
                // Apply only the local additions and removals to the disk
                // list. Resubmitting an unchanged ID is not a new approval.
                let before: HashSet<_> = baseline.github.allowlist.iter().copied().collect();
                let after: HashSet<_> = self.github.allowlist.iter().copied().collect();
                merged
                    .github
                    .allowlist
                    .retain(|id| !before.contains(id) || after.contains(id));
                let mut saved: HashSet<_> = merged.github.allowlist.iter().copied().collect();
                merged.github.allowlist.extend(
                    self.github
                        .allowlist
                        .iter()
                        .copied()
                        .filter(|id| !before.contains(id) && saved.insert(*id)),
                );
            }
        }
        self.stt.merge_changes(&baseline.stt, &mut merged.stt);
        self.tts.merge_changes(&baseline.tts, &mut merged.tts);
        if section_differs(&self.decision, &baseline.decision) {
            merged.decision = self.decision.clone();
        }
        if section_differs(&self.mcp, &baseline.mcp) {
            merged.mcp = self.mcp.clone();
        }
        if section_differs(&self.acp_agents, &baseline.acp_agents) {
            merged.acp_agents = self.acp_agents.clone();
        }
        merged
            .agent_confidence
            .merge_changes(&baseline.agent_confidence, &self.agent_confidence);
        if self.native_transport.opencode != baseline.native_transport.opencode {
            merged.native_transport.opencode = self.native_transport.opencode.clone();
        }
        if self.native_transport.kilo != baseline.native_transport.kilo {
            merged.native_transport.kilo = self.native_transport.kilo.clone();
        }
        if section_differs(&self.custom_providers, &baseline.custom_providers) {
            merged.custom_providers = self.custom_providers.clone();
        }
        // Flat fields compare directly (no section wrapper).
        if self.lsp != baseline.lsp {
            merged.lsp = self.lsp;
        }
        if self.editor != baseline.editor {
            merged.editor = self.editor.clone();
        }
        if self.telemetry != baseline.telemetry {
            merged.telemetry = self.telemetry;
        }
        if self.telemetry_prompted != baseline.telemetry_prompted {
            merged.telemetry_prompted = self.telemetry_prompted;
        }
        if self.effective_context != baseline.effective_context {
            merged.effective_context = self.effective_context;
        }
        merged
    }

    /// The user-registered ACP agent harnesses (`setup.json` →
    /// `acp_agents`), as `(name, launch command)` pairs in registration
    /// order - the exact shape [`morpheus_agents::acp
    /// ::register_custom_agents`] consumes.
    #[must_use]
    pub fn acp_agent_pairs(&self) -> Vec<(String, String)> {
        self.acp_agents
            .iter()
            .map(|entry| (entry.name.clone(), entry.command.clone()))
            .collect()
    }

    /// Replace the user-registered ACP agent set and persist.
    pub fn set_acp_agents(&mut self, agents: Vec<AcpAgentEntry>) {
        self.acp_agents = agents;
        self.save();
    }

    /// The configured custom providers as (name, base URL, family) tuples,
    /// the shape the SDK registry's registrar consumes.
    #[must_use]
    pub fn custom_provider_triples(
        &self,
    ) -> Vec<(String, String, crate::setup::CustomProviderFamily)> {
        self.custom_providers
            .iter()
            .map(|entry| (entry.name.clone(), entry.base_url.clone(), entry.family))
            .collect()
    }

    /// Replace the user-registered custom provider set and persist.
    pub fn set_custom_providers(&mut self, providers: Vec<CustomProviderEntry>) {
        self.custom_providers = providers;
        self.save();
    }

    /// The configured base URL for a local provider, if the user saved one
    /// through the ADD Provider screen.
    #[must_use]
    pub fn local_base_url(&self, provider: &str) -> Option<&str> {
        self.providers
            .local
            .get(provider)
            .map(|endpoint| endpoint.base_url.as_str())
    }

    /// Save (or replace) the base URL for a local provider and persist.
    pub fn set_local_base_url(&mut self, provider: &str, base_url: &str) {
        self.providers.local.insert(
            provider.to_string(),
            LocalEndpoint {
                base_url: base_url.to_string(),
            },
        );
        self.save();
    }

    /// Forget a local provider's configured base URL and persist.
    pub fn remove_local_base_url(&mut self, provider: &str) {
        if self.providers.local.remove(provider).is_some() {
            self.save();
        }
    }

    /// The globally persisted model id, if the user ever selected one.
    #[must_use]
    pub fn persisted_model(&self) -> Option<&str> {
        if self.model.model.is_empty() {
            None
        } else {
            Some(&self.model.model)
        }
    }

    /// Record the last model selected by the user and persist it globally.
    ///
    /// The selection is a single overwritten slot (provider + model +
    /// reasoning) - the same shape the per-session header stores.
    pub fn set_model_selection(&mut self, provider: &str, model: &str, reasoning: Option<&str>) {
        self.model.provider = provider.to_string();
        self.model.model = model.to_string();
        self.model.reasoning = reasoning.map(String::from);
        self.save();
    }

    /// The globally persisted agent mode (`crate::harness::Mode`), if the
    /// user ever cycled away from the default. Unrecognized stored names
    /// (e.g. from a newer version) fall back to `None`.
    #[must_use]
    pub fn persisted_mode(&self) -> Option<crate::harness::Mode> {
        match self.mode.mode.as_str() {
            "build" => Some(crate::harness::Mode::Build),
            "ask" => Some(crate::harness::Mode::Ask),
            "yolo" => Some(crate::harness::Mode::Yolo),
            "command" => Some(crate::harness::Mode::Command),
            "manager" => Some(crate::harness::Mode::Manager),
            _ => None,
        }
    }

    /// Record the last agent mode the user selected and persist it globally.
    ///
    /// An unchanged selection skips the disk write (cycling through the
    /// modes with Tab must not rewrite the file four times per decision).
    pub fn set_mode_selection(&mut self, mode: crate::harness::Mode) {
        let name = match mode {
            crate::harness::Mode::Build => "build",
            crate::harness::Mode::Ask => "ask",
            crate::harness::Mode::Yolo => "yolo",
            crate::harness::Mode::Command => "command",
            crate::harness::Mode::Manager => "manager",
        };
        if self.mode.mode == name {
            return;
        }
        self.mode.mode = name.to_string();
        self.save();
    }

    /// Whether the user chose an extended Anthropic prompt-cache TTL (any
    /// wish above the 5-minute default maps onto the 1h TTL - the only
    /// extended value the API supports).
    #[must_use]
    pub fn anthropic_cache_ttl_1h(&self) -> bool {
        self.cache.anthropic_ttl_min > 5
    }

    /// The extended OpenAI prompt-cache retention the user chose
    /// (`None` = the model-dependent default; any wish maps onto the 24h
    /// retention - the only extended value the API supports).
    #[must_use]
    pub fn openai_cache_retention(&self) -> Option<&'static str> {
        (self.cache.openai_retention_min > 0).then_some("24h")
    }
}

#[cfg(test)]
pub(crate) static CONFIG_DIR_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[cfg(test)]
mod tests {
    /// Serializes tests that redirect the config directory: `config_dir()`
    /// reads the process-wide environment (`MORPHEUS_CONFIG_DIR`), and cargo
    /// runs test threads in parallel. Shared with every OTHER test in this
    /// crate that touches the env var (`uninstall`), so the two can never
    /// interleave each other's override.
    use super::CONFIG_DIR_LOCK as ENV_LOCK;

    /// Redirect `setup.json` to a scratch config dir for the test's
    /// lifetime. Every `save()` reached through a test MUST run under this:
    /// without it the test persists DEFAULTS over the developer's real
    /// `~/.config/morpheus/setup.json` - a settings-vanishing bug caused by the
    /// test suite itself (found while investigating the multi-process
    /// lost-update regression; same symptom, third distinct cause).
    struct IsolatedConfig {
        /// Keeps the scratch dir alive for the guard's lifetime; the value
        /// itself is never read (the path is already in the env override).
        _dir: tempfile::TempDir,
    }

    impl IsolatedConfig {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("scratch config dir");
            // SAFETY: ENV_LOCK serializes env mutation across tests; the
            // override is removed when the guard drops.
            unsafe { std::env::set_var("MORPHEUS_CONFIG_DIR", dir.path()) };
            Self { _dir: dir }
        }
    }

    impl Drop for IsolatedConfig {
        fn drop(&mut self) {
            unsafe { std::env::remove_var("MORPHEUS_CONFIG_DIR") };
        }
    }

    #[test]
    fn routing_round_trips_summarization_models_in_order() {
        let mut setup = super::Setup::default();
        setup.routing.fallbacks.clear();
        setup.routing.summarization_models = vec![
            super::FallbackEntry {
                provider: "ollama".into(),
                model: "first".into(),
            },
            super::FallbackEntry {
                provider: "openrouter".into(),
                model: "second".into(),
            },
        ];
        let restored: super::Setup =
            serde_json::from_str(&serde_json::to_string(&setup).unwrap()).unwrap();
        assert_eq!(restored.routing.summarization_models[0].model, "first");
        assert_eq!(restored.routing.summarization_models[1].model, "second");
        assert!(restored.routing.fallbacks.is_empty());
    }

    #[test]
    fn prompt_corrector_routes_round_trip_as_one_ordered_mixed_chain() {
        let mut setup = super::Setup::default();
        setup.routing.fallback_prompt_corrector = vec![
            super::PromptCorrectorFallback::Model {
                provider: "openrouter".into(),
                model: "openai/gpt-5".into(),
            },
            super::PromptCorrectorFallback::Acp {
                agent: "codex".into(),
            },
            super::PromptCorrectorFallback::Model {
                provider: "groq".into(),
                model: "openai/gpt-oss-120b".into(),
            },
        ];

        let restored: super::Setup =
            serde_json::from_str(&serde_json::to_string(&setup).unwrap()).unwrap();

        assert_eq!(
            restored.routing.fallback_prompt_corrector,
            setup.routing.fallback_prompt_corrector
        );
    }
    use super::*;

    #[test]
    fn default_setup_is_valid_json() {
        let setup = Setup::default();
        let json = serde_json::to_string_pretty(&setup).unwrap();
        let parsed: Setup = serde_json::from_str(&json).unwrap();
        assert!(parsed.appearance.bell_enabled);
        assert!(!parsed.appearance.transparent_background);
        assert_eq!(parsed.tools.tool_call_mode, "native");
        assert!(parsed.providers.local.is_empty());
        assert_eq!(parsed.cache.anthropic_ttl_min, 0);
        assert_eq!(parsed.cache.openai_retention_min, 0);
        // Telemetry is DEFAULT-ON (opt-out, industry standard): absent
        // field, empty file and corrupt file all resolve to ON. Users who
        // want out flip the Settings toggle or set MORPHEUS_TELEMETRY=off.
        assert!(parsed.telemetry);
        // Effective context is DEFAULT-OFF: the full window is used.
        assert!(!parsed.effective_context);
        let legacy: Setup = serde_json::from_str("{}").unwrap();
        assert!(legacy.telemetry);
        assert!(!legacy.effective_context);
    }

    #[test]
    fn legacy_voice_migrates_to_tts_and_stt() {
        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();
        let defaults = Setup::default();
        assert!(defaults.tts.auto_generate);
        assert!(defaults.stt.noise_filter);
        let path = setup_path();
        std::fs::write(
            &path,
            r#"{
                "voice": {"enabled": false, "voice": 42, "speed": 1.25, "noise_filter": false},
                "stt": {"model_dir": "/models/whisper"}
            }"#,
        )
        .unwrap();
        let mut setup = Setup::load();
        assert!(setup.save());
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(json.get("voice").is_none());
        assert!(json["tts"].get("noise_filter").is_none());
        assert_eq!(json["tts"]["auto_generate"], false);
        assert_eq!(json["tts"]["speaker"], 42);
        assert_eq!(json["tts"]["speed"], 1.25);
        assert_eq!(json["stt"]["noise_filter"], false);
        assert_eq!(json["stt"]["model_dir"], "/models/whisper");

        assert_eq!(serde_json::to_value(Setup::load()).unwrap(), json);
    }

    #[test]
    fn tts_runtime_edit_keeps_a_concurrent_speaker_change() {
        let baseline = Setup::default();
        let mut local = baseline.clone();
        let mut disk = baseline.clone();
        local.tts.num_threads = 4;
        local.tts.idle_timeout_secs = Some(90);
        disk.tts.speaker = 42;
        disk.tts.language = "pt-br".into();

        let merged = local.merged_over(&baseline, disk);
        assert_eq!(merged.tts.num_threads, 4);
        assert_eq!(merged.tts.idle_timeout_secs, Some(90));
        assert_eq!(merged.tts.speaker, 42);
        assert_eq!(merged.tts.language, "pt-br");
    }

    #[test]
    fn canonical_audio_settings_take_precedence_over_legacy_voice() {
        let setup: Setup = serde_json::from_str(
            r#"{
                "voice": {"speaker": 42, "noise_filter": false},
                "tts": {"speaker": 7},
                "stt": {"noise_filter": true}
            }"#,
        )
        .unwrap();
        assert_eq!(setup.tts.speaker, 7);
        assert!(setup.stt.noise_filter);
    }

    /// The telemetry consent flag round-trips and stays default-on: a legacy
    /// config without the key loads ON (opt-out), a saved `false` (explicit
    /// opt-out) survives the reload.
    #[test]
    fn telemetry_consent_is_opt_out_and_roundtrips() {
        let mut setup = Setup::default();
        assert!(setup.telemetry, "default is on");
        setup.telemetry = false;
        let json = serde_json::to_string(&setup).unwrap();
        let loaded: Setup = serde_json::from_str(&json).unwrap();
        assert!(!loaded.telemetry);
        // A legacy file that never mentioned telemetry loads ON (opt-out).
        let legacy: Setup = serde_json::from_str(r#"{"appearance": {}}"#).unwrap();
        assert!(legacy.telemetry);
    }

    /// The first-run prompt marker starts unset (so a fresh install is asked)
    /// and round-trips once answered. It is independent from the consent flag
    /// itself: `telemetry_prompted` records that the box was shown, while
    /// `telemetry` records the answer.
    #[test]
    fn telemetry_prompt_marker_starts_unset_and_roundtrips() {
        let mut setup = Setup::default();
        assert!(
            !setup.telemetry_prompted,
            "a new install must still show the consent box"
        );
        setup.telemetry_prompted = true;
        let json = serde_json::to_string(&setup).unwrap();
        let loaded: Setup = serde_json::from_str(&json).unwrap();
        assert!(loaded.telemetry_prompted);
    }

    /// The effective-context toggle round-trips and stays default-off: a
    /// legacy config without the key loads OFF (full window).
    #[test]
    fn effective_context_is_opt_in_and_roundtrips() {
        let mut setup = Setup::default();
        assert!(!setup.effective_context, "default is off");
        setup.effective_context = true;
        let json = serde_json::to_string(&setup).unwrap();
        let loaded: Setup = serde_json::from_str(&json).unwrap();
        assert!(loaded.effective_context);
        let legacy: Setup = serde_json::from_str(r#"{"appearance": {}}"#).unwrap();
        assert!(!legacy.effective_context);
    }

    /// Free-form duration parsing: bare minutes, unit suffixes, mixed
    /// forms, defaults - and the invalid inputs that must be rejected.
    #[test]
    fn cache_duration_parse_and_format_roundtrip() {
        assert_eq!(parse_cache_duration(""), Ok(None));
        assert_eq!(parse_cache_duration("default"), Ok(None));
        assert_eq!(parse_cache_duration("0m"), Ok(Some(0)));
        assert_eq!(parse_cache_duration("45"), Ok(Some(45)));
        assert_eq!(parse_cache_duration("45m"), Ok(Some(45)));
        assert_eq!(parse_cache_duration("90 M"), Ok(Some(90)));
        assert_eq!(parse_cache_duration("1h"), Ok(Some(60)));
        assert_eq!(parse_cache_duration("1H30m"), Ok(Some(90)));
        assert_eq!(parse_cache_duration("2 h"), Ok(Some(120)));
        assert!(parse_cache_duration("abc").is_err());
        assert!(parse_cache_duration("1.5h").is_err());
        assert!(parse_cache_duration("25h").is_err());
        assert!(parse_cache_duration("100000000000m").is_err());

        assert_eq!(format_cache_duration(0), "default");
        assert_eq!(format_cache_duration(45), "45m");
        assert_eq!(format_cache_duration(60), "1h");
        assert_eq!(format_cache_duration(90), "1h30m");
        assert_eq!(format_cache_duration(1440), "24h");

        // The mapping accessors: Anthropic maps anything above 5 minutes
        // onto the 1h TTL; OpenAI maps anything above 0 onto 24h.
        let mut setup = Setup::default();
        assert!(!setup.anthropic_cache_ttl_1h());
        assert_eq!(setup.openai_cache_retention(), None);
        setup.cache.anthropic_ttl_min = 30;
        setup.cache.openai_retention_min = 1440;
        assert!(setup.anthropic_cache_ttl_1h());
        assert_eq!(setup.openai_cache_retention(), Some("24h"));
    }

    /// The last agent mode is a single overwritten slot that round-trips
    /// through setup.json, and an absent/unknown `mode` category in an old
    /// config loads as "no selection yet" (the Build default applies).
    #[test]
    fn mode_selection_is_overwritten_and_roundtrips() {
        // set_mode_selection persists: the config dir must be a scratch
        // dir, never the developer's real setup.json. The env lock comes
        // FIRST: mutating the var under the lock is the only ordering that
        // keeps two env-touching tests from interleaving.
        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();
        let mut setup = Setup::default();
        assert_eq!(setup.persisted_mode(), None);

        setup.set_mode_selection(crate::harness::Mode::Ask);
        assert_eq!(setup.persisted_mode(), Some(crate::harness::Mode::Ask));

        // A later selection OVERWRITES the slot - no history is kept.
        setup.set_mode_selection(crate::harness::Mode::Command);
        assert_eq!(setup.persisted_mode(), Some(crate::harness::Mode::Command));

        let restored: Setup =
            serde_json::from_str(&serde_json::to_string(&setup).unwrap()).unwrap();
        assert_eq!(
            restored.persisted_mode(),
            Some(crate::harness::Mode::Command)
        );

        // An old config without the `mode` category loads with no selection.
        let legacy: Setup = serde_json::from_str(r#"{"appearance": {}}"#).unwrap();
        assert_eq!(legacy.persisted_mode(), None);

        // An unrecognized stored name (future version) is ignored, not a
        // crash or a wrong mode.
        let unknown: Setup = serde_json::from_str(r#"{"mode": {"mode": "warp"}}"#).unwrap();
        assert_eq!(unknown.persisted_mode(), None);
    }

    #[test]
    fn roundtrip_persists_and_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("setup.json");

        let mut setup = Setup::default();
        setup.appearance.theme = "dracula".to_string();
        setup.appearance.transparent_background = true;
        setup.tools.disabled = vec!["bash".to_string()];
        setup.providers.local.insert(
            "llamacpp".to_string(),
            LocalEndpoint {
                base_url: "http://127.0.0.1:9999".to_string(),
            },
        );

        let json = serde_json::to_string_pretty(&setup).unwrap();
        std::fs::write(&path, &json).unwrap();

        let loaded: Setup = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(loaded.appearance.theme, "dracula");
        assert!(loaded.appearance.transparent_background);
        assert_eq!(loaded.tools.disabled, vec!["bash".to_string()]);
        assert_eq!(
            loaded.local_base_url("llamacpp"),
            Some("http://127.0.0.1:9999")
        );
    }

    #[test]
    fn mcp_section_defaults_empty_and_roundtrips() {
        // Legacy files without the section load as "no servers".
        let legacy: Setup = serde_json::from_str("{}").unwrap();
        assert!(legacy.mcp.servers.is_empty());

        let mut setup = Setup::default();
        setup.mcp.servers.push(crate::mcp::McpServerEntry {
            name: "docs".to_string(),
            transport: crate::mcp::McpTransport::Http(crate::mcp::HttpTransport {
                url: "https://example.com/mcp".to_string(),
                headers: Default::default(),
                api_key_env: None,
                timeout_ms: 1000,
            }),
            enabled: false,
        });
        let json = serde_json::to_string_pretty(&setup).unwrap();
        let loaded: Setup = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.mcp.servers.len(), 1);
        assert_eq!(loaded.mcp.servers[0].name, "docs");
        assert!(!loaded.mcp.servers[0].enabled);
    }

    #[test]
    fn hooks_switches_default_on_and_roundtrip_independently() {
        // Missing fields → both events enabled (preserves old configs that
        // only carried the single legacy `enabled` switch).
        let parsed: Setup = serde_json::from_str(r#"{"hooks": {}}"#).unwrap();
        assert!(parsed.hooks.pre_tool_use_enabled);
        assert!(parsed.hooks.post_tool_use_enabled);

        let mut setup = Setup::default();
        setup.hooks.post_tool_use_enabled = false;
        setup.hooks.events.insert(
            "PreToolUse".to_string(),
            vec![HookEntry {
                name: "block rm".to_string(),
                matcher: "bash_run".to_string(),
                command: "exit 2".to_string(),
                timeout: Some(5),
            }],
        );
        let json = serde_json::to_string(&setup);
        let loaded: Setup = serde_json::from_str(&json.unwrap()).unwrap();
        assert!(loaded.hooks.pre_tool_use_enabled);
        assert!(!loaded.hooks.post_tool_use_enabled);
        assert_eq!(loaded.hooks.events["PreToolUse"].len(), 1);
        assert_eq!(loaded.hooks.events["PreToolUse"][0].command, "exit 2");
    }

    /// Unknown keys from older configs (e.g. the removed free-gateway
    /// opt-in) are ignored on load.
    #[test]
    fn unknown_legacy_keys_are_ignored() {
        let legacy: Setup =
            serde_json::from_str(r#"{"providers":{"zen_public_opt_in":true}}"#).unwrap();
        assert!(legacy.providers.local.is_empty());
    }

    /// The skills section: legacy files without it fall back to the
    /// `~/.skills` default, a configured list replaces it, and tilde
    /// prefixes expand against `$HOME` (unexpandable entries are dropped).
    #[test]
    fn skills_config_defaults_and_tilde_expansion() {
        // Legacy file without the section → the ~/.skills default.
        let legacy: Setup = serde_json::from_str("{}").unwrap();
        assert!(legacy.skills.dirs.is_empty());
        assert_eq!(legacy.skills.resolved_dirs().len(), 1);
        assert!(legacy.skills.resolved_dirs()[0].ends_with("/.skills"));

        // Round-trip of a custom list + filters.
        let mut setup = Setup::default();
        setup.skills.dirs = vec!["~/myskills".into(), "/opt/skills".into()];
        setup.skills.recursive = true;
        setup.skills.ignore = vec!["deprecated-*".into()];
        let json = serde_json::to_string(&setup).unwrap();
        let loaded: Setup = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.skills.dirs, setup.skills.dirs);
        assert!(loaded.skills.recursive);
        assert_eq!(loaded.skills.ignore, vec!["deprecated-*".to_string()]);

        // Tilde expansion with a resolvable home (pure core - no env access).
        let resolved = loaded.skills.resolved_dirs_with(Some("/home/tester"));
        assert_eq!(
            resolved,
            vec![
                "/home/tester/myskills".to_string(),
                "/opt/skills".to_string()
            ]
        );

        // Entries that keep a bare `~` prefix without a home are dropped.
        assert_eq!(
            loaded.skills.resolved_dirs_with(None),
            vec!["/opt/skills".to_string()]
        );
    }

    /// The WhatsApp section: a legacy file without it loads as the most
    /// restrictive policy (self-chat only, no contacts, no groups), and a
    /// configured allowlist round-trips unchanged.
    #[test]
    fn whatsapp_access_defaults_to_self_chat_only_and_roundtrips() {
        let legacy: Setup = serde_json::from_str("{}").unwrap();
        assert!(legacy.whatsapp.self_chat);
        assert!(legacy.whatsapp.contacts.is_empty());
        assert!(legacy.whatsapp.groups.is_empty());

        let mut setup = Setup::default();
        setup.whatsapp.self_chat = false;
        setup.whatsapp.contacts = vec![WhatsAppEntry::new("5511912345678")];
        setup.whatsapp.groups = vec![WhatsAppEntry {
            id: "120363012345678901@g.us".into(),
            enabled: false,
        }];
        let json = serde_json::to_string_pretty(&setup).unwrap();
        assert!(
            json.contains(r#""whatsapp""#),
            "the section persists under its name, got: {json}"
        );
        let loaded: Setup = serde_json::from_str(&json).unwrap();
        assert!(!loaded.whatsapp.self_chat);
        assert_eq!(
            loaded.whatsapp.contacts,
            vec![WhatsAppEntry::new("5511912345678")]
        );
        assert_eq!(
            loaded.whatsapp.groups,
            vec![WhatsAppEntry {
                id: "120363012345678901@g.us".into(),
                enabled: false,
            }]
        );

        // A setup file written before the toggle existed stores bare
        // strings; they load as ENABLED entries instead of failing or
        // (worse) silently losing access.
        let legacy: Setup =
            serde_json::from_str(r#"{"whatsapp":{"contacts":["+55 11 91234-5678"],"groups":[]}}"#)
                .unwrap();
        assert_eq!(
            legacy.whatsapp.contacts,
            vec![WhatsAppEntry::new("+55 11 91234-5678")]
        );
        assert!(legacy.whatsapp.contacts[0].enabled);
        // A partial section written before the self-chat switch existed must
        // not read as "self-chat off": adding a contact is not a way to deny
        // the account's own chat.
        assert!(legacy.whatsapp.self_chat);
    }

    /// The global model selection is a single overwritten slot that
    /// round-trips through setup.json, and an absent `model` category in an
    /// old config loads as "no selection yet".
    #[test]
    fn model_selection_is_overwritten_and_roundtrips() {
        // set_model_selection persists: the config dir must be a scratch
        // dir, never the developer's real setup.json. The env lock comes
        // FIRST (same ordering contract as the mode-selection test).
        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("setup.json");

        let mut setup = Setup::default();
        assert_eq!(setup.persisted_model(), None);

        // Selecting a model persists provider + model + reasoning.
        setup.set_model_selection("nvidia", "deepseek-ai/deepseek-v4-pro", Some("high"));
        assert_eq!(setup.persisted_model(), Some("deepseek-ai/deepseek-v4-pro"));
        assert_eq!(setup.model.provider, "nvidia");
        assert_eq!(setup.model.reasoning.as_deref(), Some("high"));

        // A later selection OVERWRITES the slot - no history is kept.
        setup.set_model_selection("groq", "openai/gpt-oss-120b", None);
        assert_eq!(setup.persisted_model(), Some("openai/gpt-oss-120b"));
        assert_eq!(setup.model.provider, "groq");
        assert_eq!(setup.model.reasoning, None);

        let json = serde_json::to_string_pretty(&setup).unwrap();
        std::fs::write(&path, &json).unwrap();
        let loaded: Setup = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(loaded.persisted_model(), Some("openai/gpt-oss-120b"));
        assert_eq!(loaded.model.provider, "groq");
        assert_eq!(loaded.model.reasoning, None);

        // An old config without the `model` category loads with no selection.
        let legacy: Setup = serde_json::from_str(r#"{"appearance": {}}"#).unwrap();
        assert_eq!(legacy.persisted_model(), None);
    }

    /// The decision section: files without it load as "on with the
    /// measured default floor" (opt-out), the kind-discriminated model
    /// round-trips 1:1 against `ModelKind` shapes (named variants +
    /// `Custom` with repo/subfolder), the termination audit keeps its
    /// own enable flag and confidence floor, and both section names
    /// deserialize - `model_decision` (current) and `checkup` (legacy).
    #[test]
    fn decision_section_defaults_and_kind_roundtrip() {
        // Legacy file without the section → audit on (default-ON), default floor.
        let legacy: Setup = serde_json::from_str("{}").unwrap();
        assert!(legacy.decision.termination.enabled);
        assert!((legacy.decision.termination.min_confidence - 0.75).abs() < f64::EPSILON);
        assert!(matches!(
            legacy.decision.model,
            super::DecisionModel::English
        ));

        // Round-trip of a named kind + enabled audit: serializes as
        // `model_decision`, the section name a reader of setup.json sees.
        let mut setup = Setup::default();
        setup.decision.model = super::DecisionModel::Multilingual;
        setup.decision.termination.enabled = true;
        setup.decision.termination.min_confidence = 0.8;
        let json = serde_json::to_string_pretty(&setup).unwrap();
        assert!(
            json.contains(r#""model_decision""#),
            "the section persists under its explicit name, got: {json}"
        );
        let loaded: Setup = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            loaded.decision.model,
            super::DecisionModel::Multilingual
        ));
        assert!(loaded.decision.termination.enabled);
        assert!((loaded.decision.termination.min_confidence - 0.8).abs() < f64::EPSILON);

        // The `custom` kind round-trips its repo/subfolder payload under
        // the CURRENT section name...
        let custom_json = serde_json::json!({
            "model_decision": {
                "model": {
                    "kind": "custom",
                    "repo": "/tmp/laya-eval/english",
                    "subfolder": null
                },
                "termination": {"enabled": true, "min_confidence": 0.7}
            }
        });
        let parsed: Setup = serde_json::from_value(custom_json).unwrap();
        match parsed.decision.model {
            super::DecisionModel::Custom { repo, subfolder } => {
                assert_eq!(repo, "/tmp/laya-eval/english");
                assert_eq!(subfolder, None);
            }
            other => panic!("expected Custom, got {other:?}"),
        }
        assert!(parsed.decision.termination.enabled);
        assert!((parsed.decision.termination.min_confidence - 0.7).abs() < f64::EPSILON);

        // ...and under the LEGACY alias, so files written before the
        // rename keep loading unchanged.
        let legacy_section: Setup =
            serde_json::from_str(r#"{"checkup": {"termination": {"enabled": false}}}"#).unwrap();
        assert!(!legacy_section.decision.termination.enabled);
    }

    // ── Cross-process persistence (the settings-vanishing regression) ──────

    /// REGRESSION (settings vanishing across processes): two morpheus processes
    /// share one setup.json. B changes the theme and saves; A - still
    /// holding its own older in-memory copy - then changes the model and
    /// saves. The old save wrote A's WHOLE in-memory struct, erasing B's
    /// theme. The save must merge: sections A did not touch follow the disk.
    #[test]
    fn save_from_a_stale_process_keeps_the_other_process_change() {
        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();

        // Seed the disk so both processes have a real baseline.
        let seed = Setup::default();
        std::fs::write(setup_path(), serde_json::to_string_pretty(&seed).unwrap()).unwrap();

        // Process A loads.
        let mut process_a = Setup::load();
        // Process B loads and changes ONLY the theme.
        let mut process_b = Setup::load();
        process_b.appearance.theme = "dracula".to_string();
        process_b.save();

        // Process A changes ONLY the model - through the same accessor the
        // model dialog uses (it persists inside the setter).
        process_a.set_model_selection("groq", "openai/gpt-oss-120b", None);

        // The NEXT load sees BOTH changes.
        let reloaded = Setup::load();
        assert_eq!(
            reloaded.appearance.theme, "dracula",
            "a concurrent process's theme change must survive process A's save"
        );
        assert_eq!(
            reloaded.persisted_model(),
            Some("openai/gpt-oss-120b"),
            "process A's own change must persist too"
        );
    }

    #[test]
    fn stale_issue_editors_preserve_concurrent_changes_to_other_delegation_fields() {
        use crate::github::issues::routing::{Choice, Destination, NewWorkMode};
        use crate::session::execution::PrimaryHarness;

        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();
        assert!(Setup::default().save());

        let mut destination = Setup::load();
        let mut harness = Setup::load();
        let mut mode = Setup::load();
        let mut fallback = Setup::load();
        Choice::Destination(Destination::NewPane).apply(&mut destination.github.delegation);
        Choice::AutoHarness.apply(&mut harness.github.delegation);
        Choice::Mode(NewWorkMode::Yolo).apply(&mut mode.github.delegation);
        fallback
            .github
            .delegation
            .fallback_harness
            .push(PrimaryHarness::Morpheus);
        assert!(destination.save());
        assert!(harness.save());
        assert!(mode.save());
        assert!(fallback.save());

        let routing = Setup::load().github.delegation;
        assert_eq!(routing.destination, Destination::NewPane);
        assert_eq!(routing.mode, NewWorkMode::Yolo);
        assert!(routing.harness_auto);
        assert_eq!(routing.fallback_harness, [PrimaryHarness::Morpheus]);
    }

    #[test]
    fn stale_github_settings_cannot_restore_a_revoked_allowlist_entry() {
        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();
        let mut seed = Setup::default();
        seed.github.allowlist = vec!["user:42".parse().unwrap(), "app:101".parse().unwrap()];
        assert!(seed.save());

        let mut security = Setup::load();
        let mut repository = Setup::load();
        let mut allowlist_editor = Setup::load();
        security.github.allowlist.remove(0);
        assert!(security.save());

        repository.github.repository = "morpheus/demo".into();
        assert!(repository.save());
        assert_eq!(repository.github.allowlist, security.github.allowlist);
        repository.github.approval_mode = super::GitHubApprovalMode::AskUnlessAllowlisted;
        assert!(repository.save());
        assert_eq!(Setup::load().github, repository.github);

        allowlist_editor
            .github
            .allowlist
            .push("user:43".parse().unwrap());
        assert!(allowlist_editor.save());
        assert_eq!(
            Setup::load().github.allowlist,
            ["app:101", "user:43"].map(|id| id.parse().unwrap())
        );
    }

    /// True conflict (both processes changed the SAME section): the local
    /// user's latest action wins - they can see and react to it, unlike a
    /// foreign change that happened behind their back.
    #[test]
    fn same_section_changed_by_both_processes_lets_the_local_change_win() {
        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();

        let seed = Setup::default();
        std::fs::write(setup_path(), serde_json::to_string_pretty(&seed).unwrap()).unwrap();

        let mut process_a = Setup::load();
        let mut process_b = Setup::load();
        process_b.appearance.theme = "dracula".to_string();
        process_b.save();

        process_a.appearance.theme = "nord".to_string();
        process_a.save();

        assert_eq!(
            Setup::load().appearance.theme,
            "nord",
            "the last local save wins a true same-section conflict"
        );
    }

    /// A save must never leave a half-written file behind: the write lands
    /// in a temp file and is renamed over the target. A crash mid-write
    /// used to truncate setup.json, and the next launch reset EVERYTHING
    /// (the corruption half of the settings-vanishing report).
    #[test]
    fn save_is_atomic_and_leaves_no_temp_file() {
        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();

        let mut setup = Setup::default();
        setup.appearance.theme = "dracula".to_string();
        setup.save();

        let path = setup_path();
        assert!(
            !path.with_extension("json.tmp").exists(),
            "the temp file must be consumed by the rename"
        );
        // The on-disk file is complete, parseable JSON - never a fragment.
        let parsed: Setup = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed.appearance.theme, "dracula");
    }

    /// A corrupt setup.json is quarantined beside the original instead of
    /// being silently reset: nothing is lost, and the cause stays visible.
    /// The old `unwrap_or_default` made truncation look like "the user
    /// never configured anything".
    #[test]
    fn corrupt_setup_json_is_quarantined_not_silently_reset() {
        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();

        let path = setup_path();
        std::fs::write(&path, "{\"appearance\": { \"theme\": \"drac").unwrap();

        let loaded = Setup::load();
        assert_eq!(
            loaded.appearance.theme, "",
            "an unparsable file loads defaults"
        );
        assert!(!path.exists(), "the corrupt file must move out of the way");
        let quarantine = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("setup.json.corrupt-")
            })
            .expect("the corrupt file must be quarantined beside the original");
        assert!(
            std::fs::read_to_string(quarantine.path())
                .unwrap()
                .starts_with("{\"appearance\""),
            "the quarantine must preserve the original bytes"
        );
    }

    /// When another process holds the config lock past the wait window, the
    /// save is SKIPPED (the change stays in memory for the next save) - it
    /// must never block forever, and must never clobber the locked file.
    #[test]
    fn save_under_a_foreign_lock_is_skipped_not_clobbered() {
        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();

        let path = setup_path();
        let mut setup = Setup::default();
        setup.save(); // seed the disk
        let disk_before = std::fs::read_to_string(&path).unwrap();

        // A foreign process holds the lock for longer than we are willing
        // to wait (tests shrink the window; production waits only 250ms -
        // saves are millisecond-scale, so longer contention means a stuck
        // holder, and save runs on the UI thread).
        let holder = acquire_config_lock(&path, std::time::Duration::ZERO).unwrap();
        setup.lock_wait = std::time::Duration::from_millis(80);
        setup.appearance.theme = "dracula".to_string();
        setup.save();
        drop(holder);

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            disk_before,
            "a skipped save must not touch the locked file"
        );
        // The in-memory change survives for the NEXT save (once the lock is
        // free), which persists it.
        setup.lock_wait = std::time::Duration::from_secs(1);
        setup.save();
        assert_eq!(Setup::load().appearance.theme, "dracula");
    }

    /// A fresh in-memory `Setup` (never loaded - no disk baseline) still
    /// writes wholesale: there is nothing to merge with, so the explicit
    /// state is authoritative. This pins the "first save creates the file"
    /// path the isolation-dependent tests above never exercise.
    #[test]
    fn first_save_without_a_baseline_writes_wholesale() {
        let _env_guard = ENV_LOCK.lock();
        let _isolated = IsolatedConfig::new();

        let mut setup = Setup {
            lsp: false,
            ..Setup::default()
        };
        setup.save();
        let reloaded = Setup::load();
        assert!(!reloaded.lsp);
        // The next save's baseline is this file, so an unrelated concurrent
        // change is honored from now on (covered by the stale-process test).
    }

    // ── Merge-schema tripwire ───────────────────────────────────────────────

    /// Nudge the FIRST scalar found inside a JSON value (recursing through
    /// arrays and objects) so it differs from the original. Tag keys of
    /// serde enums (`kind`, `type`) are never touched: renaming one would
    /// break deserialization instead of changing a value. Returns `false`
    /// when the value contains no nudgeable scalar (empty structures).
    fn bump_first_scalar(value: &mut serde_json::Value) -> bool {
        match value {
            serde_json::Value::Bool(b) => {
                *b = !*b;
                true
            }
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    *value = serde_json::json!(i + 1);
                } else if let Some(f) = n.as_f64() {
                    *value = serde_json::json!(f + 1.0);
                } else {
                    return false;
                }
                true
            }
            serde_json::Value::String(s) => {
                s.push_str("-changed");
                true
            }
            serde_json::Value::Array(items) => items.iter_mut().any(bump_first_scalar),
            serde_json::Value::Object(map) => map
                .iter_mut()
                .filter(|(key, _)| key.as_str() != "kind" && key.as_str() != "type")
                .any(|(_, item)| bump_first_scalar(item)),
            serde_json::Value::Null => false,
        }
    }

    #[test]
    fn transport_choices_merge_independently() {
        let baseline = Setup::default();
        let mut local = baseline.clone();
        local.native_transport.opencode = "acp".to_string();
        let mut disk = baseline.clone();
        disk.native_transport.kilo = "acp".to_string();

        let merged = local.merged_over(&baseline, disk);
        assert!(merged.native_transport.overrides().opencode_acp);
        assert!(merged.native_transport.overrides().kilo_acp);
    }

    #[test]
    fn merging_appearance_preserves_wallpaper_and_theme_edits() {
        let mut baseline = Setup::default();
        baseline.appearance.wallpaper = "/tmp/legacy.png".into();
        baseline.appearance.wallpaper_position = Some([0.5, 0.5]);
        let mut themed = baseline.clone();
        themed.appearance.theme = "dracula".into();
        themed.appearance.wallpaper = "/tmp/terminal.png".into();
        themed.appearance.wallpaper_position = None;
        let mut decorated = baseline.clone();
        let desktop = DesktopWallpaper {
            path: "/tmp/desktop.png".into(),
            position: [0.25, 0.75],
            dimensions: Some([0.8, 0.6]),
            z_index: Some("999999999999999999999999999999999999999".into()),
        };
        decorated.appearance.set_desktop_wallpapers(vec![desktop.clone()]);

        for merged in [
            themed.merged_over(&baseline, decorated.clone()),
            decorated.merged_over(&baseline, themed.clone()),
        ] {
            assert_eq!(merged.appearance.theme, "dracula");
            assert_eq!(merged.appearance.wallpaper, "/tmp/terminal.png");
            assert_eq!(merged.appearance.desktop_wallpapers(), [desktop.clone()]);
        }
    }

    /// SCHEMA TRIPWIRE for the save-time merge: every serialized top-level
    /// field of `Setup` must be honored by `merged_over` - a field changed
    /// locally (against a default baseline, disk unchanged) must WIN the
    /// merge. Without this test, adding a new section to `Setup` and
    /// forgetting to add it to `merged_over` would compile fine and then
    /// silently DROP that field's local changes on every concurrent save
    /// (the exact class of bug these changes fix, reintroduced by growth).
    #[test]
    fn merged_over_honors_every_serialized_field() {
        let baseline = Setup::default();
        let base_json = serde_json::to_value(&baseline).unwrap();
        let serde_json::Value::Object(defaults) = base_json else {
            panic!("Setup must serialize as a JSON object");
        };

        let mut checked = 0usize;
        for field in defaults.keys() {
            // Build the "local" state by nudging one scalar inside this
            // field, through the SAME serde round-trip the real merge path
            // uses (this is also what keeps the test honest about renames
            // and tagged enums).
            let mut local_json = serde_json::to_value(&baseline).unwrap();
            let slot = local_json
                .get_mut(field.as_str())
                .expect("field just listed");
            if !bump_first_scalar(slot) {
                // A field with no nudgeable scalar (e.g. an empty map in the
                // default) cannot be tested through this construction - the
                // per-section merge tests cover it concretely.
                continue;
            }
            let local: Setup = serde_json::from_value(local_json.clone()).unwrap();
            assert_ne!(
                serde_json::to_value(&local).unwrap(),
                serde_json::to_value(&baseline).unwrap(),
                "the nudge must actually change field {field}"
            );

            // Disk = baseline (another process wrote nothing we care about):
            // the merge must adopt the LOCAL change for this field and leave
            // everything else at the disk value.
            let merged = local.merged_over(&baseline, baseline.clone());
            let merged_json = serde_json::to_value(&merged).unwrap();
            assert_eq!(
                merged_json.get(field),
                local_json.get(field),
                "merged_over dropped the local change to `{field}` - \
                 add the field to the merge (a Setup field not handled by \
                 merged_over loses its local changes whenever a concurrent \
                 process saves)"
            );
            let retained = baseline.merged_over(&baseline, local);
            assert_eq!(
                serde_json::to_value(retained).unwrap().get(field),
                local_json.get(field)
            );
            checked += 1;
        }
        assert!(
            checked >= 10,
            "the merge tripwire must cover the real schema (checked {checked})"
        );
    }
}
