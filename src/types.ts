export interface PreviewState {
  title: string;
  details: string;
  state: string;
  status: string;
  start: number | null;
  image: string;
  large_image: string;
  small_image: string;
  large_text: string;
  small_text: string;
  vars: Record<string, string>;
  vndb_id: string;
}

export interface RouteEntryStored {
  name: string;
  seconds: number;
  acc?: number;
  order?: number;
  count?: boolean;
  category?: string;
}

export interface RouteRow {
  name: string;
  seconds: number;
  acc: number;
  order: number;
  count: boolean;
  category: string;
}

export interface RouteInput {
  name: string;
  seconds: number;
  acc: number;
  count?: boolean;
  category?: string;
  order?: number;
}

/** VNDB API votes are integer tenths (10–100), or null for no vote. */
export type VndbVote = number | null;

export interface HookHostSettings {
  codepage: number;
  flush_delay_ms: number;
  max_buffer_size: number;
  max_cache_len: number;
  max_output_len: number;
  inject_delay_ms: number;
  win32_generic_hooks: boolean;
}

export type FilterKind =
  | "dedup_char_repeat"
  | "dedup_line_repeat"
  | "dedup_sentence_repeat"
  | "dedup_suffix_shrink"
  | "dedup_prefix_grow"
  | "filter_line_breaks"
  | "remove_spaces"
  | "filter_control_chars"
  | "filter_non_shift_jis"
  | "strip_ruby_braces"
  | "strip_html_tags"
  | "unicode_normalize"
  | "extract_brackets_only"
  | "filter_ascii_punct"
  | "filter_digits"
  | "filter_latin_letters"
  | "truncate_lines"
  | "string_replace";

export interface ReplaceRule {
  enabled: boolean;
  pattern: string;
  replacement: string;
  is_regex: boolean;
  use_escape: boolean;
}

export interface TextFilterRule {
  kind: FilterKind;
  enabled: boolean;
  repeat_count?: number;
  replace_with_space_for_non_cjk?: boolean;
  line_count?: number;
  from_end?: boolean;
  replace_rules?: ReplaceRule[];
}

export interface SavedThreadMatcher {
  hookname: string;
  hookcode: string;
  ctx: number;
  ctx2: number;
  match_any_ctx: boolean;
}

export interface GameEntry {
  texthook?: {
    codepage?: number;
    use_custom_hook_settings?: boolean;
    host_settings?: Partial<HookHostSettings>;
    text_filters?: TextFilterRule[];
    selected_threads?: SavedThreadMatcher[];
    custom_hook_codes?: string[];
  };
  title?: string;
  original?: string;
  romanized?: string;
  exe?: string;
  vndb_id?: string;
  image?: string;
  vndb_image?: string;
  custom_cover_url?: string;
  developer?: string;
  year?: string;
  released?: string;
  total_seconds?: number;
  manual?: boolean;
  vndb_synced?: boolean;
  vndb_labels?: string[];
  vndb_vote?: string; // Display units, e.g. "2.5", "10" or "".
  vndb_started?: string;
  vndb_finished?: string;
  vndb_notes?: string;
  rating_average?: string | number;
  rating_weighted?: string | number;
  vndb_rank?: string;
  vndb_popularity?: string;
  vndb_votes?: string | number;
  bangumi_id?: string;
  bangumi_checked_id?: string;
  bangumi_checked_authed?: boolean;
  bangumi_url?: string;
  bangumi_rating?: string;
  bangumi_rank?: string;
  bangumi_votes?: string;
  egs_id?: string;
  egs_median?: string;
  egs_average?: string;
  egs_rank?: string;
  egs_votes?: string;
  length_minutes?: string | number;
  length_votes?: string | number;
  process_names?: string[];
  emulator?: string;
  emulator_title_id?: string;
  emulator_rom_path?: string;
  routes?: RouteEntryStored[];
  [key: string]: unknown;
}

export interface RunningGameEntry {
  game: GameEntry;
  exe_name: string;
}

export interface EngineStateSnapshot {
  sequence: number;
  sampled_at: number;
  status_since: number;
  clock_running: boolean;
  pending_seconds: number;
  stats_revision: number;
  game: GameEntry | null;
  status: string | null;
  preview: PreviewState | null;
  session_seconds: number;
  total_seconds: number;
  presence_enabled: boolean;
  record_time: boolean;
  time_suppressed_finished?: boolean;
  idle_seconds: number;
  pinned_exe: string | null;
  last_error: string;
  rpc_error?: string;
  rpc_connected: boolean;
  card_shown: boolean;
}

export interface AppInfo {
  version: string;
  github_repo: string;
  app_dir: string;
  install_dir: string;
  debug_enabled: boolean;
  debug_env_enabled?: boolean;
}

export interface DataSummary {
  games: number;
  sessions: number;
}

export interface TemplateConfig {
  name: string;
  details: string;
  state: string;
  details_enabled?: boolean;
  state_enabled?: boolean;
}

export interface PresenceConfig {
  large_image_mode?: string;
  custom_large_image?: string;
  large_text?: string;
  small_image_mode?: string;
  custom_small_image?: string;
  small_text?: string;
  show_timer?: boolean;
  button_enabled?: boolean;
  button_label?: string;
  button_url?: string;
  session_time_format?: string;
  total_time_format?: string;
}

export interface LauncherEntry {
  name: string;
  type: "le" | "galfc" | "custom";
  le_path?: string;
  guid?: string;
  galfc_path?: string;
  command?: string;
}

export interface VndbConfig {
  api_token?: string;
  username?: string;
  user_id?: string;
  permissions?: string[];
  enable_search?: boolean;
  enable_list_sync?: boolean;
  sync_labels?: number[];
  auto_sync_on_start?: boolean;
  auto_mark_playing?: boolean;
}

export interface RatingsConfig {
  fetch_vndb_rank?: boolean;
  fetch_bangumi?: boolean;
  fetch_erogamescape?: boolean;
}

export interface ScreenshotConfig {
  path?: string;
  hotkey?: string;
  sound?: string;
  trim_bars?: boolean;
  copy_clipboard?: boolean;
  hide_cursor?: boolean;
}

export interface LibraryHeaderState {
  order?: number[];
  hidden?: number[];
  widths?: number[];
}

export type LibrarySortBy =
  | "default"
  | "title"
  | "year"
  | "playtime"
  | "last_read"
  | "vndb_rating"
  | "bangumi_rating"
  | "egs_rating";

export type LibrarySortDir = "asc" | "desc";

export interface UiConfig {
  font_family?: string;
  font_apply_all?: boolean;
  sidebar_collapsed?: boolean;
  library_view?: "list" | "grid";
  library_filter?: string;
  library_page_size?: number;
  library_columns?: number[];
  library_header?: LibraryHeaderState;
  launcher_columns?: number[];
  cover_width?: number;
  sort_by?: LibrarySortBy;
  sort_dir?: LibrarySortDir;
  [key: string]: unknown;
}

export interface TextHookConfig {
  enabled?: boolean;
  auto_attach?: boolean;
  auto_copy?: boolean;
  auto_copy_lines?: number;
  copy_paused?: boolean;
  pause_hotkey?: string;
  flush_delay_ms?: number;
  dedup_repeated_chars?: boolean;
  merge_line_breaks?: boolean;
  remove_spaces?: boolean;
  drop_consecutive_duplicates?: boolean;
  codepage?: number;
  count_skipped_in_progress?: boolean;
  max_buffer_size?: number;
  max_cache_len?: number;
  max_output_len?: number;
  inject_delay_ms?: number;
  win32_generic_hooks?: boolean;
  auto_select_matching_contexts?: boolean;
  text_filters?: TextFilterRule[];
}

export type CountLanguage = "jp" | "cn" | "zh_cn" | "zh_tw" | "en" | "unknown";

export type ProgressMode =
  | "local_scan"
  | "japanese_jiten"
  | "chinese_chars_only"
  | "chinese_estimated"
  | "custom_target";

export interface HookAnalyticsSnapshot {
  game_key: string;
  session_total_chars: number;
  session_unique_chars: number;
  session_skipped_lines: number;
  session_reading_seconds: number;
  session_speed_cph: number | null;
  session_speed_with_punct_cph: number | null;
  total_chars_read: number;
  unique_chars_read: number;
  skipped_lines: number;
  hook_reading_seconds: number;
  overall_speed_cph: number | null;
  overall_speed_with_punct_cph: number | null;
  skip_active: boolean;
  progress_mode: ProgressMode;
  progress_mode_explicit: boolean;
  progress_language: CountLanguage;
  cn_ratio: number;
  custom_target_chars: number;
  jiten_chars: number;
  jiten_url: string;
  jiten_title: string;
  jiten_fetched_at: number;
  target_chars: number | null;
  progress_percent: number | null;
  remaining_chars: number | null;
  estimated_remaining_seconds: number | null;
  is_estimated: boolean;
}

export interface HookLogEntry {
  id: number;
  ts: number;
  level: "info" | "warn" | "error" | string;
  source: "rust" | "lunahook" | string;
  message: string;
}

export type RuntimeInstallStatus =
  | { status: "not_installed"; hook_dir: string }
  | { status: "installed"; version: string; installed_at: string; hook_dir: string }
  | {
      status: "corrupted_or_blocked";
      version: string;
      missing_files: string[];
      mismatched_files: string[];
      hook_dir: string;
    };

export interface HookThreadInfo {
  handle: number;
  id: string;
  pid: number;
  addr: number;
  ctx: number;
  ctx2: number;
  hook_code: string;
  hook_name: string;
  is_embed: boolean;
  signature: string;
  last_text: string;
  line_count: number;
}

export interface TextHookHistoryEntry {
  id: number;
  ts: number;
  session: string;
  text: string;
}

export interface TextHookHistoryPage {
  game_key: string;
  entries: TextHookHistoryEntry[];
  file_size_bytes: number;
  total_lines: number;
  total_lines_exact: boolean;
  has_more: boolean;
  next_before_offset: number;
}

export interface TextHookHistoryAppendEvent {
  replaces_tail: boolean;
  game_key: string;
  entry: TextHookHistoryEntry;
  file_size_bytes: number;
}

export interface TextHookInstallProgress {
  stage: string;
  downloaded_bytes: number;
  total_bytes: number;
  percent: number;
  version: string;
  message: string;
}

export interface TextHookSnapshot {
  install_status: RuntimeInstallStatus;
  installing: boolean;
  settings: Required<TextHookConfig>;
  state: "not_installed" | "idle" | "attaching" | "attached" | "error";
  attached_pid: number | null;
  has_codepage_override: boolean;
  target_arch: "x86" | "x64" | null;
  target_arch_label: string;
  target_game_title: string;
  target_game_key: string;
  target_exe_lower: string;
  target_vndb_id: string;
  threads: HookThreadInfo[];
  selected_thread_id: string | null;
  selected_thread_ids: string[];
  selected_handles: number[];
  selected_thread_sig: string | null;
  saved_selected_threads: SavedThreadMatcher[];
  saved_hook_codes: string[];
  active_codepage: number;
  use_custom_hook_settings: boolean;
  effective_host_settings: HookHostSettings;
  effective_text_filters: TextFilterRule[];
  current_session_id: string;
  burst_throttled: boolean;
  history_file_size_bytes: number;
  history_count: number;
  analytics: HookAnalyticsSnapshot;
  log_count: number;
  last_error: string;
  error_code: string;
}

export interface AppConfig {
  client_id?: string;
  theme?: string;
  m3e_seed?: string;
  language?: string;
  library_title_mode?: "original" | "romanized";
  debug_log?: boolean;
  close_to_tray?: boolean;
  updates?: Partial<Record<import("./lib/updates").Component, Partial<import("./lib/updates").Preferences>>>;
  auto_check?: boolean;
  auto_fetch_vndb?: boolean;
  skip_version?: string;
  startup_exe?: string;
  idle_seconds?: number;
  record_time?: boolean;
  stop_counting_finished_games?: boolean;
  merge_sessions_enabled?: boolean;
  merge_sessions_gap_minutes?: number;
  templates?: Record<string, TemplateConfig>;
  presence?: PresenceConfig;
  launchers?: LauncherEntry[];
  vndb?: VndbConfig;
  bangumi_token?: string;
  bangumi_username?: string;
  bangumi_nickname?: string;
  ratings?: RatingsConfig;
  screenshot?: ScreenshotConfig;
  texthook?: TextHookConfig;
  ui?: UiConfig;
  [key: string]: unknown;
}

export interface UpdateReleaseInfo {
  outcome?: import("./lib/updates").Outcome;
  status?: string;
  version?: string;
  notes?: string;
  url?: string;
  is_newer?: boolean;
  current_version?: string;
  can_self_update?: boolean;
  exe_asset?: {
    name?: string;
    browser_download_url?: string;
    size?: number;
    [key: string]: unknown;
  };
  error?: string;
}

export interface LeProfile {
  name: string;
  guid: string;
}

export interface StartupStatusInfo {
  enabled: boolean;
  target: string | null;
  exists: boolean;
  current_exe: string;
}

export interface BackupStatus {
  backups_dir: string;
  last_auto_backup: string | null;
  last_auto_file: string | null;
  auto_backup_count: number;
}

export interface ImportedFolderItem {
  folder_name: string;
  folder_path: string;
  assigned_path: string;
  path_kind: "auto_exe" | "folder_only" | string;
  vndb_id: string;
  title: string;
  exe_count: number;
}

export interface UnsureFolderItem {
  folder_name: string;
  folder_path: string;
  cleaned_query: string;
  reason_code: "no_results" | "low_confidence" | "ambiguous" | "empty_title" | "network_error" | string;
  reason_detail: string;
}

export interface DuplicateFolderItem {
  folder_name: string;
  folder_path: string;
  existing_title: string;
  vndb_id: string;
  matched_by: "folder_path" | "vndb_id" | string;
}

export interface FolderImportReport {
  root_dir: string;
  scanned: number;
  total_folders: number;
  cancelled: boolean;
  imported: ImportedFolderItem[];
  unsure: UnsureFolderItem[];
  already_in_library: DuplicateFolderItem[];
}

export type NavIndex = 0 | 1 | 2 | 3 | 4 | 5;
