//! `byom usage` and the Usage tab: requests, errors, tokens and estimated cost from the
//! request log, grouped by model, provider or local day.
use std::collections::HashMap;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::catalog::Entry;
use crate::config::Config;
use crate::providers::{self, Auth};

/// Providers billed by a subscription rather than per token.
const PLAN_PROVIDERS: &[&str] = &["anthropic", "openai", crate::codexproxy::ID, "zai", "kimi"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    Day,
    Week,
    Month,
}

impl Window {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "24h" => Some(Self::Day),
            "7d" => Some(Self::Week),
            "30d" => Some(Self::Month),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Day => "24h",
            Self::Week => "7d",
            Self::Month => "30d",
        }
    }

    pub fn from_days(days: u64) -> Self {
        match days {
            1 => Self::Day,
            7 => Self::Week,
            _ => Self::Month,
        }
    }

    pub fn seconds(self) -> u64 {
        match self {
            Self::Day => 86_400,
            Self::Week => 7 * 86_400,
            Self::Month => 30 * 86_400,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Day => "last 24 hours",
            Self::Week => "last 7 days",
            Self::Month => "last 30 days",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Model,
    Provider,
    Day,
}

impl By {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "model" => Some(Self::Model),
            "provider" => Some(Self::Provider),
            "day" => Some(Self::Day),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Provider => "provider",
            Self::Day => "day",
        }
    }

    fn header(self) -> &'static str {
        match self {
            Self::Model => "MODEL",
            Self::Provider => "PROVIDER",
            Self::Day => "DAY",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Billing {
    Plan,
    Metered,
    Unknown,
}

impl Billing {
    fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Metered => "metered",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: String,
    /// Successful requests.
    pub requests: u64,
    /// Failed requests, including rate limits.
    pub errors: u64,
    /// HTTP 429 and plan-limit failures, a subset of `errors`.
    pub rate_limited: u64,
    /// Input tokens plus cache writes.
    pub tokens_in: u64,
    pub cache_read: u64,
    pub tokens_out: u64,
    /// Metered spend; for plan-only rows, what the tokens cost at API prices.
    pub cost_usd: Option<f64>,
    pub billing: Billing,
    /// Some metered tokens had no known price and are left out of `cost_usd`.
    pub partial: bool,
}

#[derive(Default)]
struct Acc {
    requests: u64,
    errors: u64,
    rate_limited: u64,
    tokens_in: u64,
    cache_read: u64,
    tokens_out: u64,
    metered_cost: f64,
    metered_priced: u64,
    metered_unpriced: u64,
    plan_cost: f64,
    plan_priced: u64,
    plan_seen: u64,
}

impl Acc {
    fn add(&mut self, other: &Acc) {
        self.requests += other.requests;
        self.errors += other.errors;
        self.rate_limited += other.rate_limited;
        self.tokens_in += other.tokens_in;
        self.cache_read += other.cache_read;
        self.tokens_out += other.tokens_out;
        self.metered_cost += other.metered_cost;
        self.metered_priced += other.metered_priced;
        self.metered_unpriced += other.metered_unpriced;
        self.plan_cost += other.plan_cost;
        self.plan_priced += other.plan_priced;
        self.plan_seen += other.plan_seen;
    }

    fn finish(&self, key: String) -> Row {
        let metered = self.metered_priced + self.metered_unpriced;
        let (billing, cost_usd) = if metered == 0 && self.plan_seen > 0 {
            (
                Billing::Plan,
                (self.plan_priced > 0).then_some(self.plan_cost),
            )
        } else if metered == 0 {
            (Billing::Metered, Some(0.0))
        } else if self.metered_priced == 0 {
            (Billing::Unknown, None)
        } else {
            (Billing::Metered, Some(self.metered_cost))
        };
        Row {
            key,
            requests: self.requests,
            errors: self.errors,
            rate_limited: self.rate_limited,
            tokens_in: self.tokens_in,
            cache_read: self.cache_read,
            tokens_out: self.tokens_out,
            cost_usd,
            billing,
            partial: billing == Billing::Metered && self.metered_unpriced > 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub window: Window,
    pub by: By,
    pub rows: Vec<Row>,
    pub totals: Row,
}

/// Local calendar date as `YYYY-MM-DD`; UTC where the platform has no local time call.
pub fn local_date(at: u64) -> String {
    #[cfg(unix)]
    {
        let t = at as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if !unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
            return format!(
                "{:04}-{:02}-{:02}",
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday
            );
        }
    }
    utc_date(at)
}

/// Calendar date in UTC as `YYYY-MM-DD`.
pub fn utc_date(at: u64) -> String {
    let z = (at / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether a request ended in failure; entries without an outcome fail when they have no usage.
fn failed(entry: &Value) -> bool {
    match entry["outcome"].as_str() {
        Some(outcome) => outcome != "ok",
        None => entry["usage"].is_null(),
    }
}

fn rate_limited(outcome: &str) -> bool {
    outcome.contains("429") || outcome.contains("limit")
}

enum Price {
    /// Billed by subscription, with the API price when the catalog has one.
    Plan(Option<(f64, f64)>),
    Free,
    Metered(f64, f64),
    Unknown,
}

/// `metered_claude`: Claude models run on an Anthropic API key, which bills per token.
fn price(config: &Config, roster: &[Entry], model: &str, metered_claude: bool) -> Price {
    let (provider_id, _) = providers::split(model);
    let listed = roster
        .iter()
        .find(|e| e.id == model)
        .filter(|e| e.cost_input > 0.0 || e.cost_output > 0.0)
        .map(|e| (e.cost_input, e.cost_output));
    if PLAN_PROVIDERS.contains(&provider_id)
        && !(metered_claude && provider_id == providers::CLAUDE_PROVIDER)
    {
        return Price::Plan(listed);
    }
    if let Some((input, output)) = listed {
        return Price::Metered(input, output);
    }
    let local = providers::find(config, provider_id).is_some_and(|p| {
        p.auth == Auth::None
            || reqwest::Url::parse(&p.base_url)
                .ok()
                .and_then(|u| u.host_str().map(providers::is_local_host))
                .unwrap_or(false)
    });
    if local { Price::Free } else { Price::Unknown }
}

/// Aggregate the log over the window ending at `now`; `day_of` names the day of a timestamp.
pub fn aggregate(
    log: &[Value],
    roster: &[Entry],
    config: &Config,
    window: Window,
    by: By,
    now: u64,
    day_of: &dyn Fn(u64) -> String,
) -> Report {
    let start = now.saturating_sub(window.seconds());
    let mut groups: HashMap<String, Acc> = HashMap::new();
    let mut total = Acc::default();
    // A saved Anthropic key is used only when the relay cannot use Claude Code's sign-in.
    // The log does not say which one a request used, so this follows the setup as it is now.
    let metered_claude =
        providers::claude_key(config) && !(config.relay && crate::launch::claude_signed_in());
    for entry in log {
        let at = entry["at"].as_u64().unwrap_or(0);
        if at < start || at > now {
            continue;
        }
        let model = providers::canonical(entry["model"].as_str().unwrap_or("?"));
        let usage = &entry["usage"];
        let token = |name: &str| usage[name].as_u64().unwrap_or(0);
        let mut one = Acc {
            tokens_in: token("input_tokens") + token("cache_creation_input_tokens"),
            cache_read: token("cache_read_input_tokens"),
            tokens_out: token("output_tokens"),
            ..Acc::default()
        };
        if failed(entry) {
            one.errors = 1;
            one.rate_limited = u64::from(rate_limited(entry["outcome"].as_str().unwrap_or("")));
        } else {
            one.requests = 1;
        }
        let tokens = one.tokens_in + one.cache_read + one.tokens_out;
        // No cache-read price in the catalog: cache reads are priced as input.
        let cost = |input: f64, output: f64| {
            ((one.tokens_in + one.cache_read) as f64 * input + one.tokens_out as f64 * output)
                / 1_000_000.0
        };
        match price(config, roster, &model, metered_claude) {
            Price::Plan(listed) => {
                one.plan_seen = 1;
                if let Some((input, output)) = listed {
                    one.plan_priced = 1;
                    one.plan_cost = cost(input, output);
                }
            }
            Price::Metered(input, output) if tokens > 0 => {
                one.metered_priced = 1;
                one.metered_cost = cost(input, output);
            }
            Price::Free if tokens > 0 => one.metered_priced = 1,
            Price::Unknown if tokens > 0 => one.metered_unpriced = 1,
            _ => {}
        }
        let key = match by {
            By::Model => model,
            By::Provider => providers::split(&model).0.to_owned(),
            By::Day => day_of(at),
        };
        groups.entry(key).or_default().add(&one);
        total.add(&one);
    }
    let mut rows: Vec<Row>;
    if by == By::Day {
        let mut days: Vec<String> = Vec::new();
        let mut t = start;
        while t <= now {
            let d = day_of(t);
            if days.last() != Some(&d) {
                days.push(d);
            }
            t += 3600;
        }
        let last = day_of(now);
        if days.last() != Some(&last) {
            days.push(last);
        }
        rows = days
            .into_iter()
            .map(|d| groups.remove(&d).unwrap_or_default().finish(d))
            .collect();
    } else {
        rows = groups.into_iter().map(|(k, a)| a.finish(k)).collect();
        rows.sort_by(|a, b| {
            (b.requests + b.errors)
                .cmp(&(a.requests + a.errors))
                .then_with(|| a.key.cmp(&b.key))
        });
    }
    Report {
        window,
        by,
        rows,
        totals: total.finish("total".into()),
    }
}

/// Aggregate the live log against the local clock.
pub fn report(log: &[Value], roster: &[Entry], config: &Config, window: Window, by: By) -> Report {
    aggregate(log, roster, config, window, by, now(), &local_date)
}

/// Token counts as `950`, `12k` or `2.8M`.
pub fn compact(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1000 {
        format!("{}k", tokens / 1000)
    } else {
        tokens.to_string()
    }
}

/// The cost cell: `plan`, `$1.23`, or `-` when the price is unknown.
pub fn cost_cell(row: &Row) -> String {
    match (row.billing, row.cost_usd) {
        (Billing::Plan, _) => "plan".into(),
        (Billing::Metered, Some(c)) => format!("${c:.2}{}", if row.partial { "*" } else { "" }),
        _ => "-".into(),
    }
}

pub const FOOTER: &str = "Costs are estimates from public prices; cache reads are priced as input. plan = billed by subscription.";

/// Cells for one row, in column order after the key.
pub fn cells(row: &Row) -> [String; 7] {
    [
        row.requests.to_string(),
        row.errors.to_string(),
        row.rate_limited.to_string(),
        compact(row.tokens_in),
        compact(row.cache_read),
        compact(row.tokens_out),
        cost_cell(row),
    ]
}

pub const HEADERS: [&str; 7] = [
    "OK",
    "ERRORS",
    "429",
    "TOKENS IN",
    "CACHE READ",
    "OUT",
    "EST. COST",
];

/// Lines explaining `*` and `-` when they appear in the report.
pub fn legend(report: &Report) -> String {
    let mut out = String::new();
    let all = || report.rows.iter().chain([&report.totals]);
    if all().any(|r| r.partial) {
        out.push_str("* Some models have no known price and are left out of the cost.\n");
    }
    if all().any(|r| r.billing == Billing::Unknown) {
        out.push_str("- The price of these models is unknown.\n");
    }
    out
}

pub fn render_text(report: &Report) -> String {
    if report.totals.requests + report.totals.errors == 0 {
        return format!("No requests in the {}.\n", report.window.label());
    }
    let mut table: Vec<Vec<String>> = Vec::new();
    let mut head = vec![report.by.header().to_owned()];
    head.extend(HEADERS.iter().map(|h| h.to_string()));
    table.push(head);
    for row in report.rows.iter().chain([&report.totals]) {
        let mut line = vec![row.key.clone()];
        line.extend(cells(row));
        table.push(line);
    }
    let widths: Vec<usize> = (0..8)
        .map(|c| {
            table
                .iter()
                .map(|r| r[c].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut out = format!(
        "Usage, {}, by {}\n",
        report.window.label(),
        report.by.as_str()
    );
    let last = table.len() - 1;
    for (i, line) in table.iter().enumerate() {
        if i == last {
            let rule: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();
            out.push_str(&rule.join("  "));
            out.push('\n');
        }
        let cells: Vec<String> = line
            .iter()
            .enumerate()
            .map(|(c, v)| {
                if c == 0 {
                    format!("{v:<w$}", w = widths[c])
                } else {
                    format!("{v:>w$}", w = widths[c])
                }
            })
            .collect();
        out.push_str(cells.join("  ").trim_end());
        out.push('\n');
    }
    out.push('\n');
    out.push_str(FOOTER);
    out.push('\n');
    out.push_str(&legend(report));
    out
}

fn round6(c: f64) -> f64 {
    (c * 1e6).round() / 1e6
}

fn row_json(row: &Row, with_key: bool) -> Value {
    let mut v = json!({
        "requests": row.requests,
        "errors": row.errors,
        "rate_limited": row.rate_limited,
        "tokens_in": row.tokens_in,
        "cache_read": row.cache_read,
        "tokens_out": row.tokens_out,
        // Plan rows are not spend: their API-price estimate sits apart, so rows sum to totals.
        "cost_usd": row.cost_usd.filter(|_| row.billing != Billing::Plan).map(round6),
        "api_equivalent_usd": row.cost_usd.filter(|_| row.billing == Billing::Plan).map(round6),
        "billing": row.billing.as_str(),
    });
    if with_key {
        v["key"] = json!(row.key);
    }
    v
}

pub fn to_json(report: &Report) -> Value {
    json!({
        "window": report.window.as_str(),
        "by": report.by.as_str(),
        "rows": report.rows.iter().map(|r| row_json(r, true)).collect::<Vec<_>>(),
        "totals": row_json(&report.totals, false),
    })
}

/// `byom usage`.
pub fn run(window: &str, by: &str, json: bool) -> Result<()> {
    let (Some(window), Some(by)) = (Window::parse(window), By::parse(by)) else {
        bail!("Use --window 24h, 7d or 30d and --by model, provider or day.");
    };
    let config = crate::config::load()?;
    let roster = crate::catalog::roster_cached();
    let report = report(&crate::roster::log_entries(), &roster, &config, window, by);
    if json {
        println!("{}", serde_json::to_string_pretty(&to_json(&report))?);
    } else {
        print!("{}", render_text(&report));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_700_000_000 + 12 * 3600; // 2023-11-15 10:13 UTC

    fn roster() -> Vec<Entry> {
        let entry = |id: &str, provider: &str, i: f64, o: f64| Entry {
            id: id.into(),
            provider: provider.into(),
            cost_input: i,
            cost_output: o,
            ..Default::default()
        };
        vec![
            entry("deepseek/chat", "deepseek", 1.0, 2.0),
            entry("zai/glm-5", "zai", 1.0, 2.0),
            entry("groq/mystery", "groq", 0.0, 0.0),
        ]
    }

    fn ok(at: u64, model: &str, i: u64, c: u64, o: u64) -> Value {
        json!({"at": at, "model": model, "outcome": "ok",
            "usage": {"input_tokens": i, "cache_read_input_tokens": c, "output_tokens": o}})
    }

    fn fail(at: u64, model: &str, outcome: &str) -> Value {
        json!({"at": at, "model": model, "outcome": outcome, "usage": null})
    }

    fn fixture() -> Vec<Value> {
        let d = 86_400;
        vec![
            ok(NOW, "deepseek/chat", 400_000, 600_000, 500_000),
            fail(NOW, "deepseek/chat", "HTTP 500"),
            ok(NOW - d - 3600, "deepseek/chat", 1_000_000, 0, 0),
            fail(NOW - d - 3600, "deepseek/chat", "HTTP 429 rate limited"),
            ok(NOW - d - 3600, "zai/glm-5", 2_000_000, 0, 1_000_000),
            fail(NOW - 2 * d, "zai/glm-5", "HTTP 429"),
            ok(NOW - 2 * d, "groq/mystery", 10, 0, 5),
            ok(NOW - 40 * d, "deepseek/chat", 9, 9, 9),
        ]
    }

    fn run_with(window: Window, by: By) -> Report {
        aggregate(
            &fixture(),
            &roster(),
            &Config::default(),
            window,
            by,
            NOW,
            &utc_date,
        )
    }

    #[test]
    fn by_model_counts_errors_apart_and_prices_cache_as_input() {
        let r = run_with(Window::Week, By::Model);
        let ds = r.rows.iter().find(|x| x.key == "deepseek/chat").unwrap();
        assert_eq!((ds.requests, ds.errors, ds.rate_limited), (2, 2, 1));
        assert_eq!(
            (ds.tokens_in, ds.cache_read, ds.tokens_out),
            (1_400_000, 600_000, 500_000)
        );
        assert_eq!(ds.billing, Billing::Metered);
        // 2.0M input-priced tokens at $1 plus 0.5M output at $2
        assert!((ds.cost_usd.unwrap() - 3.0).abs() < 1e-9);
        let zai = r.rows.iter().find(|x| x.key == "zai/glm-5").unwrap();
        assert_eq!((zai.requests, zai.errors, zai.rate_limited), (1, 1, 1));
        assert_eq!(zai.billing, Billing::Plan);
        assert_eq!(cost_cell(zai), "plan");
        let mystery = r.rows.iter().find(|x| x.key == "groq/mystery").unwrap();
        assert_eq!(mystery.billing, Billing::Unknown);
        assert_eq!(cost_cell(mystery), "-");
        assert_eq!(r.rows.len(), 3, "the 40 day old row is outside the window");
        assert_eq!(r.totals.requests, 4);
        assert_eq!(r.totals.errors, 3);
        assert_eq!(r.totals.rate_limited, 2);
        assert!((r.totals.cost_usd.unwrap() - 3.0).abs() < 1e-9);
    }

    #[test]
    fn claude_on_an_api_key_is_metered() {
        let c = Config::default();
        let claude = "claude-opus-5-5";
        assert!(matches!(price(&c, &[], claude, false), Price::Plan(None)));
        assert!(matches!(price(&c, &[], claude, true), Price::Unknown));
        let listed = Entry {
            id: claude.into(),
            cost_input: 5.0,
            cost_output: 25.0,
            ..Default::default()
        };
        assert!(matches!(
            price(&c, &[listed], claude, true),
            Price::Metered(i, o) if i == 5.0 && o == 25.0
        ));
        // Other plan providers stay on their plan.
        assert!(matches!(price(&c, &[], "zai/glm-5", true), Price::Plan(_)));
    }

    #[test]
    fn window_limits_rows() {
        let r = run_with(Window::Day, By::Model);
        assert_eq!(r.rows.len(), 1);
        assert_eq!((r.totals.requests, r.totals.errors), (1, 1));
        let r = run_with(Window::Month, By::Provider);
        let keys: Vec<&str> = r.rows.iter().map(|x| x.key.as_str()).collect();
        assert_eq!(keys, ["deepseek", "zai", "groq"]);
    }

    #[test]
    fn by_day_is_oldest_first_with_empty_days() {
        let r = run_with(Window::Week, By::Day);
        let keys: Vec<&str> = r.rows.iter().map(|x| x.key.as_str()).collect();
        assert_eq!(keys.len(), 8);
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(keys.last(), Some(&utc_date(NOW).as_str()));
        let today = r.rows.last().unwrap();
        assert_eq!((today.requests, today.errors), (1, 1));
        let two_ago = &r.rows[r.rows.len() - 3];
        assert_eq!(two_ago.key, utc_date(NOW - 2 * 86_400));
        assert_eq!(
            (two_ago.requests, two_ago.errors, two_ago.rate_limited),
            (1, 1, 1)
        );
        assert_eq!(r.rows[0].requests + r.rows[0].errors, 0);
        assert_eq!(
            r.rows.iter().map(|x| x.requests).sum::<u64>(),
            r.totals.requests
        );
    }

    #[test]
    fn by_day_keeps_a_23_hour_day() {
        // US spring forward: 2023-03-12 02:00 EST (07:00 UTC) becomes 03:00 EDT.
        let switch = 1_678_604_400;
        let day_of = move |t: u64| utc_date(t - if t < switch { 5 * 3600 } else { 4 * 3600 });
        let now = switch + 21 * 3600 + 1800; // 2023-03-13 00:30 EDT
        let noon = switch + 9 * 3600; // 2023-03-12 12:00 EDT
        let log = vec![
            ok(noon, "deepseek/chat", 1, 0, 1),
            ok(now, "deepseek/chat", 1, 0, 1),
        ];
        let r = aggregate(
            &log,
            &roster(),
            &Config::default(),
            Window::Week,
            By::Day,
            now,
            &day_of,
        );
        let keys: Vec<&str> = r.rows.iter().map(|x| x.key.as_str()).collect();
        assert!(keys.contains(&"2023-03-12"), "{keys:?}");
        assert!(keys.windows(2).all(|w| w[0] < w[1]), "{keys:?}");
        assert_eq!(r.rows.iter().map(|x| x.requests).sum::<u64>(), 2);
    }

    #[test]
    fn legend_explains_a_partial_totals_row() {
        let log = [
            ok(NOW, "deepseek/chat", 1, 0, 1),
            ok(NOW, "groq/mystery", 1, 0, 1),
        ];
        let cfg = Config::default();
        let r = aggregate(
            &log,
            &roster(),
            &cfg,
            Window::Day,
            By::Provider,
            NOW,
            &utc_date,
        );
        assert!(r.totals.partial && r.rows.iter().all(|x| !x.partial));
        assert!(render_text(&r).contains("* Some models"));
    }

    #[test]
    fn text_has_aligned_columns_totals_and_footer() {
        let text = render_text(&run_with(Window::Week, By::Model));
        assert!(text.starts_with("Usage, last 7 days, by model\n"), "{text}");
        let lines: Vec<&str> = text.lines().collect();
        let head = lines[1];
        assert!(
            head.starts_with("MODEL") && head.contains("ERRORS") && head.contains("CACHE READ")
        );
        let ds = lines
            .iter()
            .find(|l| l.starts_with("deepseek/chat"))
            .unwrap();
        assert_eq!(ds.chars().count(), head.chars().count());
        assert!(ds.contains("$3.00"));
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("zai/glm-5") && l.ends_with("plan"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("groq/mystery") && l.ends_with('-'))
        );
        assert!(
            lines.iter().rev().nth(4).unwrap().starts_with("total"),
            "{text}"
        );
        assert!(text.contains("estimates from public prices"));
        assert!(text.contains("priced as input"));
        assert!(render_text(&run_with(Window::Day, By::Day)).contains("Usage"));
    }

    #[test]
    fn empty_window_says_so() {
        let r = aggregate(
            &[],
            &roster(),
            &Config::default(),
            Window::Week,
            By::Model,
            NOW,
            &utc_date,
        );
        assert_eq!(render_text(&r), "No requests in the last 7 days.\n");
    }

    #[test]
    fn json_has_the_documented_shape() {
        let v = to_json(&run_with(Window::Week, By::Model));
        assert_eq!(v["window"], "7d");
        assert_eq!(v["by"], "model");
        let rows = v["rows"].as_array().unwrap();
        let ds = rows.iter().find(|r| r["key"] == "deepseek/chat").unwrap();
        for field in [
            "key",
            "requests",
            "errors",
            "rate_limited",
            "tokens_in",
            "cache_read",
            "tokens_out",
            "cost_usd",
            "billing",
        ] {
            assert!(!ds[field].is_null(), "{field}");
        }
        assert_eq!(ds["billing"], "metered");
        assert!(ds["cost_usd"].is_number());
        let zai = rows.iter().find(|r| r["key"] == "zai/glm-5").unwrap();
        assert_eq!(zai["billing"], "plan");
        let unknown = rows.iter().find(|r| r["key"] == "groq/mystery").unwrap();
        assert_eq!(unknown["billing"], "unknown");
        assert!(unknown["cost_usd"].is_null());
        assert_eq!(v["totals"]["requests"], 4);
        assert_eq!(v["totals"]["rate_limited"], 2);
        assert!(v["totals"].get("key").is_none());
    }

    #[test]
    fn json_rows_sum_to_totals_and_plan_cost_is_labeled() {
        let v = to_json(&run_with(Window::Week, By::Model));
        let rows = v["rows"].as_array().unwrap();
        let sum: f64 = rows.iter().filter_map(|r| r["cost_usd"].as_f64()).sum();
        assert!((sum - v["totals"]["cost_usd"].as_f64().unwrap()).abs() < 1e-9);
        let zai = rows.iter().find(|r| r["key"] == "zai/glm-5").unwrap();
        assert!(zai["cost_usd"].is_null());
        assert!(zai["api_equivalent_usd"].as_f64().unwrap() > 0.0);
        assert!(v["totals"]["api_equivalent_usd"].is_null());
    }

    #[test]
    fn requests_column_is_headed_ok() {
        let text = render_text(&run_with(Window::Week, By::Model));
        let header = text.lines().nth(1).unwrap();
        assert!(
            header.contains(" OK ") && !header.contains("REQUESTS"),
            "{header}"
        );
    }

    #[test]
    fn utc_date_is_civil() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(1_709_164_800), "2024-02-29");
        assert_eq!(utc_date(1_700_000_000), "2023-11-14");
    }

    #[test]
    fn rejects_unknown_window_or_grouping() {
        assert!(run("1h", "model", false).is_err());
        assert!(run("7d", "role", false).is_err());
    }
}
