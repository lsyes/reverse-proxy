//! Credit balance model and aggregation (read-only).
//!
//! Upstream returns three resource sources:
//!   1. `get-user-resource-summary` — authoritative total / used / left,
//!   2. paid packages (subscriptions + purchased add-ons),
//!   3. free packages (trial / activity / reward packages), sliced per day.
//!
//! The desktop client renders four groups derived from the package codes and
//! treats the summary as the source of truth for totals. This module mirrors
//! that logic so the proxy can show the same numbers without guessing.

use chrono::{Local, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CODE_FREE: &str = "TCACA_code_001_PqouKr6QWV";
pub const CODE_PRO_MON: &str = "TCACA_code_002_AkiJS3ZHF5";
pub const CODE_PRO_YEAR: &str = "TCACA_code_003_FAnt7lcmRT";
pub const CODE_PRO_MON_PLUS: &str = "TCACA_code_005_maRGyrHhw1";
pub const CODE_GIFT: &str = "TCACA_code_006_DbXS0lrypC";
pub const CODE_ACTIVITY: &str = "TCACA_code_007_nzdH5h4Nl0";
pub const CODE_FREE_MON: &str = "TCACA_code_008_cfWoLwvjU4";
pub const CODE_EXTRA: &str = "TCACA_code_009_0XmEQc2xOf";
pub const CODE_YOUTH: &str = "TCACA_code_023_4xbGhMrE6q";
pub const CODE_ADVANCED: &str = "TCACA_code_026_BaESVICNoi";
pub const CODE_FLAGSHIP: &str = "TCACA_code_027_0FCGVA6vSa";
pub const CODE_BONUS28: &str = "TCACA_code_028_NtpWi0jzXs";
pub const CODE_BONUS29: &str = "TCACA_code_029_6wCGEWquYy";
pub const CODE_BONUS30: &str = "TCACA_code_030_BjSt89qTvr";
pub const CODE_FREE_MON_INTL: &str = "TCACA_code_035_ArVxJcGDsm";
pub const CODE_EXTRA_INTL: &str = "TCACA_code_036_lupO5WgNdG";
pub const CODE_BONUS_INTL: &str = "TCACA_code_037_WxOD3MpI2o";
pub const CODE_EXTRA38: &str = "TCACA_code_038_OhvqZtiPKr";
pub const CODE_PRO_TRIAL_MON: &str = "TCACA_code_039_KRcQj7wUat";
pub const CODE_PRO_TRIAL_YEAR: &str = "TCACA_code_040_mi9rCYg46x";
pub const CODE_BUDDY_ONE_VIP: &str = "TCACA_code_043_6oIkxT7Z0S";

pub const PAID_PACKAGE_CODES: &[&str] = &[
    CODE_PRO_MON,
    CODE_PRO_MON_PLUS,
    CODE_PRO_YEAR,
    CODE_YOUTH,
    CODE_ADVANCED,
    CODE_FLAGSHIP,
    CODE_BUDDY_ONE_VIP,
    CODE_EXTRA,
    CODE_EXTRA38,
    CODE_EXTRA_INTL,
];

pub const FREE_PACKAGE_CODES: &[&str] = &[
    CODE_FREE,
    CODE_FREE_MON,
    CODE_FREE_MON_INTL,
    CODE_GIFT,
    CODE_PRO_TRIAL_MON,
    CODE_PRO_TRIAL_YEAR,
    CODE_ACTIVITY,
    CODE_BONUS28,
    CODE_BONUS_INTL,
    CODE_BONUS29,
    CODE_BONUS30,
];

const PLAN_BASE_CODES: &[&str] = &[
    CODE_PRO_MON,
    CODE_PRO_MON_PLUS,
    CODE_PRO_YEAR,
    CODE_YOUTH,
    CODE_ADVANCED,
    CODE_FLAGSHIP,
    CODE_BUDDY_ONE_VIP,
    CODE_FREE_MON_INTL,
    CODE_PRO_TRIAL_MON,
    CODE_PRO_TRIAL_YEAR,
];
const TRIAL_PLAN_BASE_CODES: &[&str] = &[CODE_FREE_MON, CODE_FREE_MON_INTL];
const PLAN_BONUS_CODES: &[&str] = &[CODE_BONUS28, CODE_BONUS_INTL];
const ADDON_CODES: &[&str] = &[CODE_EXTRA, CODE_EXTRA38, CODE_EXTRA_INTL];
const BENEFIT_CODES: &[&str] = &[CODE_ACTIVITY, CODE_BONUS29, CODE_BONUS30];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CreditResource {
    pub id: String,
    pub package_code: String,
    pub name: String,
    pub is_daily: bool,
    pub total: f64,
    pub used: f64,
    pub left: f64,
    pub start_at: Option<i64>,
    pub expire_at: Option<i64>,
    pub refresh_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CreditGroup {
    pub kind: String,
    pub total: f64,
    pub used: f64,
    pub left: f64,
    pub nearest_expire_at: Option<i64>,
    pub nearest_usable_expire_at: Option<i64>,
    pub refresh_at: Option<i64>,
    pub is_trial_plan_base: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SummaryTotals {
    pub total: f64,
    pub left: f64,
    pub used: f64,
    pub subscription_package_code: Option<String>,
    pub is_paid_user: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CreditsUsage {
    pub usage_left: String,
    pub usage_total: String,
    pub usage_used: String,
    pub edition_type: Option<String>,
    pub subscription_package_name: Option<String>,
    pub expire_at: Option<i64>,
    pub refresh_at: Option<i64>,
    pub renew_flag: bool,
    pub package_code: Option<String>,
    pub is_unlimited: bool,
    pub resources: Vec<CreditResource>,
}

pub fn to_count(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0),
        _ => 0.0,
    }
}

fn opt_count(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64().map(|v| v.max(0.0)),
        Value::String(s) => s.trim().parse::<f64>().ok().map(|v| v.max(0.0)),
        _ => None,
    }
}

pub fn format_credit(value: f64) -> String {
    if !value.is_finite() || value <= 0.0 {
        return "0".into();
    }
    if (value - value.round()).abs() < 1e-9 {
        format!("{}", value.round() as i64)
    } else {
        let s = format!("{:.4}", value);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Parse a billing timestamp: numeric milliseconds (also numeric strings),
/// RFC3339 / ISO strings, or the client's `YYYY-MM-DD HH:MM:SS` local format.
pub fn parse_time(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => {
            let v = n.as_i64()?;
            Some(if v > 0 && v < 100_000_000_000 {
                v * 1000
            } else {
                v
            })
            .filter(|v| *v > 0)
        }
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                return None;
            }
            if s.chars().all(|c| c.is_ascii_digit()) {
                let v: i64 = s.parse().ok()?;
                return Some(if v < 100_000_000_000 { v * 1000 } else { v }).filter(|v| *v > 0);
            }
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
                return Some(dt.timestamp_millis());
            }
            for fmt in [
                "%Y-%m-%d %H:%M:%S",
                "%Y-%m-%dT%H:%M:%S",
                "%Y/%m/%d %H:%M:%S",
            ] {
                if let Ok(nd) = NaiveDateTime::parse_from_str(s, fmt) {
                    if let Some(local) = Local.from_local_datetime(&nd).earliest() {
                        return Some(local.timestamp_millis());
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn earlier(current: Option<i64>, next: Option<i64>) -> Option<i64> {
    match (current, next) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

pub fn is_daily_code(code: &str) -> bool {
    code == CODE_FREE
}

/// Resolve total / used / left for one package object.
///
/// Slice packages (`CapacityType == 4`) prefer the current slice detail and
/// fall back to the cycle capacity (domestic free packages omit the detail).
/// Other packages prefer the cumulative precise fields, falling back to the
/// cycle fields.
fn resource_capacity(raw: &Value) -> (f64, f64, f64) {
    let slice = raw
        .get("SlicePeriodUsageDetails")
        .and_then(Value::as_array)
        .and_then(|a| a.first());
    if raw.get("CapacityType").and_then(Value::as_i64) == Some(4) {
        if let Some(slice) = slice {
            let total = to_count(
                slice
                    .get("SlicePeriodCapacitySizePrecise")
                    .unwrap_or(&Value::Null),
            );
            let left = to_count(
                slice
                    .get("SlicePeriodCapacityRemainPrecise")
                    .unwrap_or(&Value::Null),
            );
            return (total, (total - left).max(0.0), left);
        }
    }
    if let Some(total) = opt_count(raw.get("CapacitySizePrecise").unwrap_or(&Value::Null)) {
        if total > 0.0 {
            let left =
                opt_count(raw.get("CapacityRemainPrecise").unwrap_or(&Value::Null)).unwrap_or(0.0);
            let used = opt_count(raw.get("CapacityUsedPrecise").unwrap_or(&Value::Null))
                .unwrap_or((total - left).max(0.0));
            return (total, used, left);
        }
    }
    let total = to_count(raw.get("CycleCapacitySizePrecise").unwrap_or(&Value::Null));
    let left = to_count(
        raw.get("CycleCapacityRemainPrecise")
            .unwrap_or(&Value::Null),
    );
    (total, (total - left).max(0.0), left)
}

pub fn parse_resource(raw: &Value) -> Option<CreditResource> {
    let id = raw.get("ResourceId").and_then(Value::as_str)?.to_string();
    let package_code = raw
        .get("PackageCode")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = raw
        .get("PackageName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let is_daily = is_daily_code(&package_code);
    let (total, used, left) = resource_capacity(raw);
    let expire_at = if is_daily {
        parse_time(raw.get("CycleEndTime").unwrap_or(&Value::Null))
    } else {
        parse_time(raw.get("DeductionEndTime").unwrap_or(&Value::Null))
            .or_else(|| parse_time(raw.get("ExpiredTime").unwrap_or(&Value::Null)))
    };
    let start_at = parse_time(raw.get("DeductionStartTime").unwrap_or(&Value::Null))
        .or_else(|| parse_time(raw.get("CycleStartTime").unwrap_or(&Value::Null)));
    let refresh_at = if is_daily {
        None
    } else {
        parse_time(raw.get("CycleEndTime").unwrap_or(&Value::Null)).map(|t| t + 1000)
    };
    Some(CreditResource {
        id,
        package_code,
        name,
        is_daily,
        total,
        used,
        left,
        start_at,
        expire_at,
        refresh_at,
    })
}

/// Parse `get-user-resource-summary` response. `data` missing is an error.
pub fn parse_summary(resp: &Value) -> Result<SummaryTotals, String> {
    let data = resp
        .get("data")
        .filter(|d| !d.is_null())
        .ok_or_else(|| "resource summary response has no data".to_string())?;
    let mut totals = SummaryTotals {
        subscription_package_code: data
            .get("SubscriptionPackageCode")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        is_paid_user: data
            .get("IsPaidUser")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ..Default::default()
    };
    if let Some(packages) = data.get("Packages").and_then(Value::as_array) {
        for p in packages {
            totals.total += to_count(p.get("CycleTotalCapacity").unwrap_or(&Value::Null));
            totals.left += to_count(p.get("CycleRemainCapacity").unwrap_or(&Value::Null));
            totals.used += to_count(p.get("CycleUsedCapacity").unwrap_or(&Value::Null));
        }
    }
    Ok(totals)
}

/// Parse one paid/free packages page. `data` missing is an error.
#[allow(dead_code)]
pub fn parse_packages(resp: &Value) -> Result<(Vec<CreditResource>, u64), String> {
    let data = resp
        .get("data")
        .filter(|d| !d.is_null())
        .ok_or_else(|| "resource packages response has no data".to_string())?;
    let total = data
        .get("TotalCount")
        .and_then(Value::as_u64)
        .or_else(|| {
            data.get("TotalCount")
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok())
        })
        .unwrap_or(0);
    let mut out = Vec::new();
    if let Some(accounts) = data.get("Accounts").and_then(Value::as_array) {
        for raw in accounts {
            if let Some(r) = parse_resource(raw) {
                out.push(r);
            }
        }
    }
    Ok((out, total))
}

/// Normalize the nested enterprise usage response:
/// `data.data.data ?? data.data ?? data` (the client tries all three shapes).
pub fn parse_enterprise_usage(resp: &Value) -> Option<(String, String, bool, Option<i64>)> {
    let d1 = resp.get("data")?;
    let d1 = if d1.get("data").is_some() {
        d1.get("data")?
    } else {
        d1
    };
    let d = if d1.get("data").is_some() {
        d1.get("data")?
    } else {
        d1
    };
    let limit = d.get("limitNum").and_then(Value::as_i64)?;
    let credit = d.get("credit").and_then(Value::as_i64).unwrap_or(0);
    let refresh = parse_time(d.get("cycleResetTime").unwrap_or(&Value::Null));
    if limit == -1 {
        return Some(("unlimited".into(), "unlimited".into(), true, refresh));
    }
    Some((
        (limit - credit).max(0).to_string(),
        limit.to_string(),
        false,
        refresh,
    ))
}

pub fn is_plan_base_code(code: &str, is_intl: bool) -> bool {
    PLAN_BASE_CODES.contains(&code) || (!is_intl && code == CODE_FREE_MON)
}

pub fn resolve_group(code: &str, is_intl: bool) -> Option<&'static str> {
    if code.is_empty() {
        return None;
    }
    if is_plan_base_code(code, is_intl) {
        return Some("planBase");
    }
    if PLAN_BONUS_CODES.contains(&code) {
        return Some("planBonus");
    }
    if ADDON_CODES.contains(&code) {
        return Some("addon");
    }
    if BENEFIT_CODES.contains(&code) {
        return Some("benefit");
    }
    if is_intl && (code == CODE_FREE_MON || code == CODE_GIFT) {
        return Some("benefit");
    }
    None
}

fn plan_base_priority(code: &str) -> i64 {
    match code {
        CODE_BUDDY_ONE_VIP => 5,
        CODE_FLAGSHIP => 4,
        CODE_ADVANCED => 3,
        CODE_PRO_MON | CODE_PRO_MON_PLUS | CODE_PRO_YEAR => 2,
        CODE_YOUTH => 1,
        _ => 0,
    }
}

/// Domestic editions suppress lower planBase tiers: only one base plan is
/// active (upgrade invalidates the trial allowance). International editions
/// keep every planBase package.
pub fn suppresses_lower_plan_base(is_intl: bool) -> bool {
    !is_intl
}

fn exhausted(r: &CreditResource) -> bool {
    r.total > 0.0 && r.left <= 0.0
}

pub fn pick_active_plan_base(
    resources: &[CreditResource],
    is_intl: bool,
) -> Option<&CreditResource> {
    if !suppresses_lower_plan_base(is_intl) {
        return None;
    }
    let mut best: Option<&CreditResource> = None;
    for r in resources {
        if !is_plan_base_code(&r.package_code, is_intl) {
            continue;
        }
        let replace = match best {
            None => true,
            Some(cur) => {
                let d = plan_base_priority(&r.package_code) - plan_base_priority(&cur.package_code);
                if d != 0 {
                    d > 0
                } else {
                    let a = (!exhausted(r)) as i64 - (!exhausted(cur)) as i64;
                    if a != 0 {
                        a > 0
                    } else {
                        r.total > cur.total
                    }
                }
            }
        };
        if replace {
            best = Some(r);
        }
    }
    best
}

pub fn is_resource_expired(r: &CreditResource, now: i64) -> bool {
    if r.is_daily {
        return false;
    }
    r.expire_at.is_some_and(|e| e > 0 && e <= now)
}

/// Group a list of resources into the four client groups (`planBase`,
/// `planBonus`, `addon`, `benefit`) in that order, omitting empty groups.
pub fn build_credit_groups(
    resources: &[CreditResource],
    is_intl: bool,
    now: i64,
) -> Vec<CreditGroup> {
    let mut buckets: std::collections::BTreeMap<&'static str, CreditGroup> = Default::default();
    let suppressed = suppresses_lower_plan_base(is_intl);
    for r in resources {
        let Some(kind) = resolve_group(&r.package_code, is_intl) else {
            continue;
        };
        if kind == "planBase" && suppressed {
            continue;
        }
        if kind != "planBase" && is_resource_expired(r, now) {
            continue;
        }
        let g = buckets.entry(kind).or_insert_with(|| CreditGroup {
            kind: kind.to_string(),
            is_trial_plan_base: true,
            ..Default::default()
        });
        if kind == "planBase" {
            g.is_trial_plan_base =
                g.is_trial_plan_base && TRIAL_PLAN_BASE_CODES.contains(&r.package_code.as_str());
        }
        g.total += r.total.max(0.0);
        g.used += r.used.max(0.0);
        g.left += r.left.max(0.0);
        if !r.is_daily {
            g.nearest_expire_at = earlier(g.nearest_expire_at, r.expire_at);
            if !exhausted(r) {
                g.nearest_usable_expire_at = earlier(g.nearest_usable_expire_at, r.expire_at);
            }
        }
        g.refresh_at = earlier(g.refresh_at, r.refresh_at);
    }
    if let Some(active) = pick_active_plan_base(resources, is_intl) {
        let expire = if active.is_daily || active.expire_at.unwrap_or(0) <= 0 {
            None
        } else {
            active.expire_at
        };
        buckets.insert(
            "planBase",
            CreditGroup {
                kind: "planBase".into(),
                total: active.total,
                used: active.used,
                left: active.left,
                nearest_expire_at: expire,
                nearest_usable_expire_at: if exhausted(active) { None } else { expire },
                refresh_at: active.refresh_at.filter(|t| *t > 0),
                is_trial_plan_base: TRIAL_PLAN_BASE_CODES.contains(&active.package_code.as_str()),
            },
        );
    }
    ["planBase", "planBonus", "addon", "benefit"]
        .into_iter()
        .filter_map(|kind| buckets.remove(kind))
        .collect()
}

/// Total/left/used fallback when the summary source failed (or is absent):
/// drop suppressed lower planBase tiers on domestic editions.
pub fn totals_from_resources(resources: &[CreditResource], is_intl: bool) -> (f64, f64, f64) {
    let active = pick_active_plan_base(resources, is_intl);
    let mut total = 0.0;
    let mut left = 0.0;
    let mut used = 0.0;
    for r in resources {
        if suppresses_lower_plan_base(is_intl)
            && is_plan_base_code(&r.package_code, is_intl)
            && active.is_some_and(|a| a.id != r.id)
        {
            continue;
        }
        total += r.total;
        left += r.left;
        used += r.used;
    }
    (total, left, used)
}

pub fn resolve_expiry_level(expire_at: Option<i64>, now: i64) -> Option<&'static str> {
    let remain = expire_at?.checked_sub(now)?;
    if remain <= 0 {
        return None;
    }
    if remain <= 86_400_000 {
        Some("critical")
    } else if remain <= 259_200_000 {
        Some("warning")
    } else {
        None
    }
}

/// Expiry-warning basis: `addon`/`benefit` use the earliest expiry among
/// packages that still have credits; subscription groups use `refreshAt`.
pub fn resolve_group_expiry_level(group: &CreditGroup, now: i64) -> Option<&'static str> {
    if group.kind == "planBase" && group.is_trial_plan_base {
        return None;
    }
    if group.total > 0.0 && group.left <= 0.0 {
        return None;
    }
    let basis = if group.kind == "addon" || group.kind == "benefit" {
        group.nearest_usable_expire_at
    } else {
        group.refresh_at
    };
    resolve_expiry_level(basis, now)
}

/// Small helper for the UI time display: `expireAt <= now` on a non-daily
/// package means it is already expired.
#[allow(dead_code)]
pub fn is_group_expired(group: &CreditGroup, now: i64) -> bool {
    group.kind != "planBase"
        && group
            .nearest_expire_at
            .is_some_and(|e| e <= now && group.left <= 0.0)
}

pub fn derive_edition(resources: &[CreditResource]) -> Option<String> {
    let has = |code: &str| resources.iter().any(|r| r.package_code == code);
    if has(CODE_FLAGSHIP) {
        Some("flagship".into())
    } else if has(CODE_ADVANCED) {
        Some("advanced".into())
    } else if has(CODE_YOUTH) {
        Some("youth".into())
    } else if has(CODE_PRO_MON) || has(CODE_PRO_MON_PLUS) || has(CODE_PRO_YEAR) {
        Some("pro".into())
    } else if has(CODE_PRO_TRIAL_MON) || has(CODE_PRO_TRIAL_YEAR) {
        Some("pro_trial".into())
    } else if !resources.is_empty() {
        Some("free".into())
    } else {
        None
    }
}

/// Compose the account's credit snapshot from the three upstream sources.
pub fn build_usage(
    summary: Option<&SummaryTotals>,
    resources: &[CreditResource],
    is_intl: bool,
    _now: i64,
) -> CreditsUsage {
    let (total, left, used) = match summary {
        Some(s) => (s.total, s.left, s.used),
        None => totals_from_resources(resources, is_intl),
    };
    let active = pick_active_plan_base(resources, is_intl).or_else(|| {
        let sub = summary.and_then(|s| s.subscription_package_code.as_deref());
        sub.and_then(|code| resources.iter().find(|r| r.package_code == code))
            .or_else(|| {
                resources
                    .iter()
                    .find(|r| r.package_code == CODE_FLAGSHIP)
                    .or_else(|| resources.iter().find(|r| r.package_code == CODE_ADVANCED))
                    .or_else(|| {
                        resources.iter().find(|r| {
                            matches!(
                                r.package_code.as_str(),
                                CODE_PRO_YEAR | CODE_PRO_MON | CODE_PRO_MON_PLUS
                            )
                        })
                    })
                    .or_else(|| resources.iter().find(|r| r.package_code == CODE_YOUTH))
                    .or_else(|| {
                        resources.iter().find(|r| {
                            matches!(
                                r.package_code.as_str(),
                                CODE_PRO_TRIAL_MON | CODE_PRO_TRIAL_YEAR
                            )
                        })
                    })
                    .or_else(|| {
                        resources
                            .iter()
                            .find(|r| r.package_code == CODE_FREE_MON_INTL)
                    })
                    .or_else(|| {
                        resources.iter().find(|r| {
                            matches!(
                                r.package_code.as_str(),
                                CODE_GIFT
                                    | CODE_FREE_MON
                                    | CODE_PRO_TRIAL_MON
                                    | CODE_PRO_TRIAL_YEAR
                            )
                        })
                    })
            })
    });
    let expire_at = active.and_then(|a| a.expire_at);
    let refresh_at = active.and_then(|a| a.refresh_at);
    CreditsUsage {
        usage_left: format_credit(left),
        usage_total: format_credit(total),
        usage_used: format_credit(used),
        edition_type: derive_edition(resources),
        subscription_package_name: active.map(|a| a.name.clone()),
        expire_at,
        refresh_at,
        renew_flag: false,
        package_code: active.map(|a| a.package_code.clone()),
        is_unlimited: false,
        resources: resources.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn resource(code: &str, total: f64, used: f64, expire_at: i64, daily: bool) -> CreditResource {
        CreditResource {
            id: format!("r-{code}-{expire_at}"),
            package_code: code.into(),
            name: code.into(),
            is_daily: daily,
            total,
            used,
            left: (total - used).max(0.0),
            start_at: None,
            expire_at: Some(expire_at),
            refresh_at: Some(expire_at + 1000),
        }
    }

    #[test]
    fn summary_missing_data_is_error() {
        assert!(parse_summary(&json!({"code": 0, "msg": "ok"})).is_err());
    }

    #[test]
    fn summary_sums_packages() {
        let resp = json!({"code": 0, "data": {
            "Packages": [
                {"PackageCode": CODE_PRO_MON, "CycleTotalCapacity": "500", "CycleRemainCapacity": "150", "CycleUsedCapacity": "350"},
                {"PackageCode": CODE_ACTIVITY, "CycleTotalCapacity": 2040.1, "CycleRemainCapacity": 2040.1, "CycleUsedCapacity": 0}
            ],
            "SubscriptionPackageCode": CODE_PRO_MON,
            "IsPaidUser": true
        }});
        let s = parse_summary(&resp).unwrap();
        assert_eq!(s.total, 2540.1);
        assert_eq!(s.left, 2190.1);
        assert_eq!(s.used, 350.0);
        assert_eq!(s.subscription_package_code.as_deref(), Some(CODE_PRO_MON));
        assert!(s.is_paid_user);
    }

    #[test]
    fn packages_parse_and_slice_capacity() {
        let resp = json!({"code": 0, "data": {"TotalCount": 2, "Accounts": [
            {"ResourceId": "a", "PackageCode": CODE_FREE, "PackageName": "free", "CapacityType": 4,
             "SlicePeriodUsageDetails": [{"SlicePeriodCapacitySizePrecise": "100", "SlicePeriodCapacityRemainPrecise": "40"}],
             "CycleEndTime": "2026-12-20 23:59:59"},
            {"ResourceId": "b", "PackageCode": CODE_EXTRA, "PackageName": "extra",
             "CapacitySizePrecise": 500, "CapacityRemainPrecise": 200, "CapacityUsedPrecise": 300,
             "CycleEndTime": "2026-12-25 00:00:00", "DeductionEndTime": "2026-12-25 00:00:00"}
        ]}});
        let (list, total) = parse_packages(&resp).unwrap();
        assert_eq!(total, 2);
        assert_eq!(list.len(), 2);
        assert!(list[0].is_daily);
        assert_eq!(list[0].total, 100.0);
        assert_eq!(list[0].left, 40.0);
        assert_eq!(list[0].used, 60.0);
        assert!(list[0].refresh_at.is_none());
        assert_eq!(list[1].total, 500.0);
        assert_eq!(list[1].used, 300.0);
        assert_eq!(list[1].left, 200.0);
        assert!(list[1].refresh_at.is_some());
    }

    #[test]
    fn packages_slice_falls_back_to_cycle() {
        let resp = json!({"data": {"TotalCount": 1, "Accounts": [
            {"ResourceId": "a", "PackageCode": CODE_FREE, "CapacityType": 4,
             "CycleCapacitySizePrecise": "50", "CycleCapacityRemainPrecise": "10",
             "CycleEndTime": "2026-12-20 23:59:59"}
        ]}});
        let (list, _) = parse_packages(&resp).unwrap();
        assert_eq!(list[0].total, 50.0);
        assert_eq!(list[0].left, 10.0);
    }

    #[test]
    fn packages_missing_data_is_error() {
        assert!(parse_packages(&json!({"code": 0})).is_err());
    }

    #[test]
    fn enterprise_usage_shapes() {
        for body in [
            json!({"data": {"limitNum": 1000, "credit": 300, "cycleResetTime": 1799000000000i64}}),
            json!({"data": {"data": {"limitNum": 1000, "credit": 300, "cycleResetTime": 1799000000000i64}}}),
            json!({"data": {"data": {"data": {"limitNum": 1000, "credit": 300, "cycleResetTime": 1799000000000i64}}}}),
        ] {
            let (left, total, unlimited, refresh) = parse_enterprise_usage(&body).unwrap();
            assert_eq!(left, "700");
            assert_eq!(total, "1000");
            assert!(!unlimited);
            assert_eq!(refresh, Some(1799000000000));
        }
        let (left, total, unlimited, _) =
            parse_enterprise_usage(&json!({"data": {"limitNum": -1, "credit": 0}})).unwrap();
        assert_eq!(left, "unlimited");
        assert_eq!(total, "unlimited");
        assert!(unlimited);
    }

    #[test]
    fn groups_classify_codes() {
        let now = 1_000_000_000;
        let far = now + 10 * 86_400_000;
        let list = vec![
            resource(CODE_FREE, 100.0, 0.0, now + 1000, true),
            resource(CODE_PRO_MON, 500.0, 100.0, far, false),
            resource(CODE_BONUS28, 100.0, 0.0, far, false),
            resource(CODE_EXTRA, 1000.0, 200.0, far, false),
            resource(CODE_ACTIVITY, 300.0, 0.0, far, false),
        ];
        let groups = build_credit_groups(&list, false, now);
        let kinds: Vec<&str> = groups.iter().map(|g| g.kind.as_str()).collect();
        assert_eq!(kinds, vec!["planBase", "planBonus", "addon", "benefit"]);
        // domestic suppresses lower plan base: free daily package is dropped in
        // favour of proMon
        assert_eq!(groups[0].total, 500.0);
        assert_eq!(groups[0].left, 400.0);
        assert_eq!(groups[2].left, 800.0);
        assert_eq!(groups[3].left, 300.0);
    }

    #[test]
    fn intl_keeps_free_mon_and_gift_in_benefit() {
        let now = 1_000_000_000;
        let far = now + 10 * 86_400_000;
        let list = vec![
            resource(CODE_FREE_MON, 100.0, 0.0, far, false),
            resource(CODE_GIFT, 50.0, 0.0, far, false),
        ];
        let intl = build_credit_groups(&list, true, now);
        let kinds: Vec<&str> = intl.iter().map(|g| g.kind.as_str()).collect();
        assert_eq!(kinds, vec!["benefit"]);
        assert_eq!(intl[0].total, 150.0);
        let cn = build_credit_groups(&list, false, now);
        assert_eq!(cn.len(), 1);
        assert_eq!(cn[0].kind, "planBase");
    }

    #[test]
    fn expired_and_exhausted_resources_are_handled() {
        let now = 1_000_000_000;
        let past = now - 1000;
        let list = vec![
            resource(CODE_EXTRA, 100.0, 0.0, past, false),
            resource(CODE_ACTIVITY, 100.0, 100.0, now + 1000, false),
        ];
        let groups = build_credit_groups(&list, false, now);
        // expired addon ignored; exhausted benefit stays but does not warn
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].kind, "benefit");
        assert_eq!(resolve_group_expiry_level(&groups[0], now), None);
    }

    #[test]
    fn nearest_usable_expire_skips_exhausted_packages() {
        let now = 1_000_000_000;
        let list = vec![
            resource(CODE_ACTIVITY, 100.0, 100.0, now + 3_600_000, false),
            resource(CODE_BONUS29, 100.0, 0.0, now + 50 * 3_600_000, false),
        ];
        let groups = build_credit_groups(&list, false, now);
        let g = &groups[0];
        assert_eq!(g.nearest_expire_at, Some(now + 3_600_000));
        assert_eq!(g.nearest_usable_expire_at, Some(now + 50 * 3_600_000));
        assert_eq!(resolve_group_expiry_level(g, now), Some("warning"));
    }

    #[test]
    fn expiry_levels() {
        let now = 1_000_000_000;
        assert_eq!(
            resolve_expiry_level(Some(now + 23 * 3_600_000), now),
            Some("critical")
        );
        assert_eq!(
            resolve_expiry_level(Some(now + 25 * 3_600_000), now),
            Some("warning")
        );
        assert_eq!(resolve_expiry_level(Some(now + 73 * 3_600_000), now), None);
        assert_eq!(resolve_expiry_level(None, now), None);
    }

    #[test]
    fn usage_uses_summary_totals_and_falls_back_to_resources() {
        let now = 1_000_000_000;
        let far = now + 10 * 86_400_000;
        let list = vec![
            resource(CODE_PRO_MON, 500.0, 100.0, far, false),
            resource(CODE_EXTRA, 2040.1, 0.0, far, false),
        ];
        let summary = SummaryTotals {
            total: 2540.1,
            left: 2440.1,
            used: 100.0,
            ..Default::default()
        };
        let u = build_usage(Some(&summary), &list, false, now);
        assert_eq!(u.usage_total, "2540.1");
        assert_eq!(u.usage_left, "2440.1");
        assert_eq!(u.usage_used, "100");
        // _now kept for API symmetry; silence unused in tests via usage above
        assert_eq!(u.edition_type.as_deref(), Some("pro"));
        let fallback = build_usage(None, &list, false, now);
        assert_eq!(fallback.usage_total, "2540.1");
    }

    #[test]
    fn format_credit_trims() {
        assert_eq!(format_credit(0.0), "0");
        assert_eq!(format_credit(100.0), "100");
        assert_eq!(format_credit(2540.1), "2540.1");
    }

    #[test]
    fn parses_billing_times() {
        assert_eq!(parse_time(&json!(1797745090930i64)), Some(1797745090930));
        assert_eq!(parse_time(&json!(1797745090i64)), Some(1797745090000));
        assert_eq!(parse_time(&json!("1797745090930")), Some(1797745090930));
        assert!(parse_time(&json!("2026-12-20 23:59:59")).is_some());
        assert_eq!(parse_time(&json!("")), None);
    }
}
