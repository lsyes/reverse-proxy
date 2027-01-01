export type AccountStatus = "active" | "cooldown" | "invalid" | "disabled";

export interface AccountStats {
  requests: number;
  successes: number;
  failures: number;
  prompt_tokens: number;
  completion_tokens: number;
  total_latency_ms: number;
}

export interface Account {
  id: string;
  name: string;
  uid: string;
  status: AccountStatus;
  enabled: boolean;
  invalid: boolean;
  masked_token: string;
  has_refresh_token: boolean;
  expires_at: number | null;
  refresh_expires_at: number | null;
  endpoint: string | null;
  weight: number;
  created_at: number;
  last_used_at: number | null;
  last_refresh_at: number | null;
  last_error: string | null;
  stats: AccountStats;
  enterprise_id?: string | null;
  domain?: string | null;
  is_oversea?: boolean;
  checkin_last_at?: number | null;
  checkin_last_date?: string | null;
  checkin_checked_in?: boolean | null;
  checkin_last_credit?: number | null;
  checkin_last_streak?: number | null;
  checkin_last_error?: string | null;
  checkin_skip_reason?: string | null;
  credits_left?: string | null;
  credits_total?: string | null;
  credits_used?: string | null;
  credits_edition?: string | null;
  credits_expire_at?: number | null;
  credits_refresh_at?: number | null;
  credits_unlimited?: boolean;
  credits_checked_at?: number | null;
  credits_error?: string | null;
  credits_stale?: boolean;
  credits_groups?: CreditGroup[];
}

export interface CreditGroup {
  kind: "planBase" | "planBonus" | "addon" | "benefit";
  total: string;
  used: string;
  left: string;
  nearest_expire_at: number | null;
  nearest_usable_expire_at: number | null;
  refresh_at: number | null;
  is_trial_plan_base: boolean;
  expiry_level: "critical" | "warning" | null;
}

export interface CheckinSummary {
  enabled: boolean;
  interval_secs: number;
  today: string;
  accounts: Array<{
    id: string;
    name: string;
    status: string;
    eligible: boolean;
    today_checked_in: boolean;
    checked_in?: boolean | null;
    credit: number | null;
    streak_days: number | null;
    last_at: number | null;
    last_date?: string | null;
    error: string | null;
    skip_reason: string | null;
  }>;
  credits_today: number;
  claimed_today: number;
  eligible_total: number;
  total: number;
}

export interface CreditsSummary {
  accounts: Array<{
    id: string;
    name: string;
    status?: string;
    left: string | null;
    total: string | null;
    used: string | null;
    edition: string | null;
    unlimited: boolean;
    refresh_at?: number | null;
    expire_at?: number | null;
    checked_at: number | null;
    error: string | null;
    stale: boolean;
    groups: CreditGroup[];
  }>;
  expiring_72h: Array<{
    account_id: string;
    account_name: string;
    kind: string;
    left: string;
    expire_at: number | null;
    level: string;
  }>;
  unlimited_count: number;
  total_left: string;
}

export interface RequestRecord {
  at: number;
  model: string;
  account_id: string;
  account_name: string;
  stream: boolean;
  ok: boolean;
  status: number;
  latency_ms: number;
  prompt_tokens: number;
  completion_tokens: number;
  credit?: number | null;
  cache_hit_tokens?: number;
  cache_miss_tokens?: number;
  cache_write_tokens?: number;
  error: string | null;
}

export interface Totals {
  requests: number;
  successes: number;
  failures: number;
  prompt_tokens: number;
  completion_tokens: number;
  total_latency_ms: number;
}

export interface LogsResponse {
  recent: RequestRecord[];
  totals: Totals;
}

export interface Settings {
  rotation_strategy: "round_robin" | "least_recent" | "weighted";
  max_retries: number;
  cooldown_secs: number;
  failure_cooldown_secs: number;
  refresh_before_secs: number;
  sync_local_auth: boolean;
  local_auth_path: string;
  require_api_key: boolean;
  default_model: string;
  checkin_enabled?: boolean;
  checkin_interval_secs?: number;
  checkin_endpoint?: string | null;
  credits_refresh_interval_secs?: number;
}

export interface Overview {
  started_at: number;
  now: number;
  totals: Totals;
  accounts: Array<{
    id: string;
    name: string;
    uid: string;
    status: AccountStatus;
    enabled: boolean;
    expires_at: number | null;
    last_used_at: number | null;
    last_error: string | null;
    stats: AccountStats;
  }>;
  recent: RequestRecord[];
  settings: Settings;
  upstream: { endpoint: string };
  models_cached: number;
}

export interface ModelInfo {
  id: string;
  name: string | null;
  context_window: number | null;
  max_output_tokens: number | null;
  supports_tools: boolean;
  supports_reasoning: boolean;
  supports_images: boolean;
  tags: string[];
  description_zh: string | null;
  description_en: string | null;
  reasoning?: unknown;
  only_reasoning?: boolean;
  url?: string | null;
  api?: string | null;
}

export interface ApiKey {
  id: string;
  name: string;
  key: string;
  enabled: boolean;
  created_at: number;
  last_used_at: number | null;
  request_count: number;
}

export interface Info {
  name: string;
  version: string;
  bind: string;
  upstream: string;
  started_at: number;
  now: number;
  endpoints: { openai: string[]; anthropic: string[]; responses?: string[] };
}
