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

export interface GameEntry {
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

export interface UiConfig {
  sidebar_collapsed?: boolean;
  library_view?: "list" | "grid";
  library_filter?: string;
  library_page_size?: number;
  library_columns?: number[];
  library_header?: LibraryHeaderState;
  launcher_columns?: number[];
  [key: string]: unknown;
}

export interface AppConfig {
  client_id?: string;
  theme?: string;
  m3e_seed?: string;
  language?: string;
  library_title_mode?: "original" | "romanized";
  debug_log?: boolean;
  close_to_tray?: boolean;
  auto_check?: boolean;
  auto_fetch_vndb?: boolean;
  skip_version?: string;
  startup_exe?: string;
  idle_seconds?: number;
  record_time?: boolean;
  templates?: Record<string, TemplateConfig>;
  presence?: PresenceConfig;
  launchers?: LauncherEntry[];
  vndb?: VndbConfig;
  ratings?: RatingsConfig;
  screenshot?: ScreenshotConfig;
  ui?: UiConfig;
  [key: string]: unknown;
}

export interface UpdateReleaseInfo {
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

export type NavIndex = 0 | 1 | 2 | 3 | 4;
