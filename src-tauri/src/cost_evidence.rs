//! Phase 2A.18 — cost evidence: what the application can actually prove about
//! money, and what it must refuse to claim.
//!
//! Read-only analytics. Nothing here creates a charge, contacts a provider,
//! reads a billing account, changes a route, a model, a price or a job, and no
//! decision path reads this module.
//!
//! ## The audited state of the evidence
//!
//! The schema (migrations 001–024) stores no financial amount, no currency and
//! no billing reference. The provider parsers keep token counts only
//! (`OpenAiUsage`, `AnthropicUsage`, `GeminiUsage`, `OpenRouterChatUsage`), and
//! the one token figure a chat call returns lives in a transient response and
//! is never stored against a job. The two cost-looking values in the codebase —
//! `llm.rs` `cost_per_1m_tokens` and `openrouter.rs` catalog `pricing` — are a
//! static ranking hint and a public price list; the code itself documents the
//! first as "not billing data".
//!
//! So the honest answer to "how much did this cost?" is: **unknown, because no
//! actual cost was ever recorded**. [`report`] therefore reports the population
//! and the coverage denominator, and states actual cost as unavailable. It does
//! not emit `0.00` for a missing charge, does not multiply tokens by a price
//! list, and does not price local inference from hardware or electricity.
//!
//! ## Why the reconciliation pipeline exists
//!
//! A report that can only say "nothing" would have to be redesigned the day a
//! real source appears, and a redesign is where double counting and mixed
//! currencies enter. The pure pipeline below is therefore complete and tested
//! against real record shapes — duplicates, conflicts, currency separation,
//! exact decimals, overflow, deleted jobs, contradicted attribution — while
//! [`RECORDED_COST_RECORDS`] is the audited, empty set the store can produce
//! today. When a provider-reported amount is eventually captured, only the
//! loader changes; the accounting rules do not.
//!
//! ## Money rules (conservative by construction)
//!
//! 1. An amount is parsed from source text into an exact decimal
//!    ([`Amount`]): scaled `i128` units, never binary floating point. Source
//!    precision is preserved; nothing is silently rounded.
//! 2. Amounts are only ever summed **inside one currency**. There is no
//!    conversion, no exchange rate and no cross-currency total.
//! 3. A negative amount is invalid: no source in this application carries
//!    refund semantics, so a credit interpretation would be invented.
//! 4. A missing cost is never zero. Zero is accepted only from a verifiable
//!    source that explicitly recorded a zero.
//! 5. Records with the same identity are duplicates; records that disagree
//!    about the same job and currency are conflicts. Neither is summed: the
//!    first occurrence wins for duplicates, and the whole conflicted group is
//!    excluded from verified totals and reported.
//! 6. Estimates are reported in their own list and never enter actual totals.
//! 7. Coverage and cost are separate: the coverage denominator is every job
//!    row, which is trustworthy even when no amount exists. A coverage ratio of
//!    `0/N` is not presented as a financial result — the state says
//!    [`CostCoverageState::NoSource`] instead.

use crate::project::ProjectState;
use crate::routing_feedback::{EvidenceLevel, MIN_SAMPLE, Ratio, USABLE_SAMPLE};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

pub const COST_SCHEMA_VERSION: u32 = 1;
/// The loader issues exactly this many statements, whatever the job count.
pub const COST_QUERY_COUNT: u32 = 1;
/// Decimal places preserved from a source amount.
pub const MAX_AMOUNT_SCALE: u8 = 8;
/// Significant digits accepted from a source amount. The bound keeps
/// [`Amount::checked_cmp`] and [`Amount::checked_add`] exact: a 30-digit value
/// rescaled by at most 8 decimal places still fits in an `i128`.
pub const MAX_AMOUNT_DIGITS: usize = 30;

const PROVIDER_UNVERIFIED: &str = "provider attribution cannot be verified";
const MODEL_UNVERIFIED: &str = "model attribution cannot be verified";
const NO_JOB: &str = "no job attribution";
const DELETED_JOB: &str = "job no longer present";

// ---------------------------------------------------------------------------
// Money
// ---------------------------------------------------------------------------

/// An exact decimal amount: `units × 10⁻ˢᶜᵃˡᵉ`.
///
/// Parsing preserves the source's own decimal places, addition aligns to the
/// wider scale with checked arithmetic, and conversion back to text never
/// rounds. Money is therefore never accumulated in binary floating point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Amount {
    units: i128,
    scale: u8,
}

fn pow10(exponent: u8) -> Option<i128> {
    let mut value: i128 = 1;
    for _ in 0..exponent {
        value = value.checked_mul(10)?;
    }
    Some(value)
}

impl Amount {
    pub const ZERO: Amount = Amount { units: 0, scale: 0 };

    /// Parse `"12.34"` into exact units. Exponent notation, grouping separators,
    /// multiple decimal points, an empty value and over-long values are
    /// rejected rather than guessed at.
    pub fn parse(text: &str) -> Result<Amount, &'static str> {
        let trimmed = text.trim();
        let body = match trimmed.strip_prefix('-') {
            Some(rest) => rest,
            None => trimmed.strip_prefix('+').unwrap_or(trimmed),
        };
        if body.is_empty() {
            return Err("empty amount");
        }
        let mut parts = body.split('.');
        let whole = parts.next().unwrap_or("");
        let fraction = parts.next().unwrap_or("");
        if parts.next().is_some() {
            return Err("more than one decimal point");
        }
        if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("invalid amount");
        }
        if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("invalid amount");
        }
        if fraction.len() > MAX_AMOUNT_SCALE as usize {
            return Err("too many decimal places");
        }
        if whole.len() + fraction.len() > MAX_AMOUNT_DIGITS {
            return Err("amount out of range");
        }
        let digits = format!("{whole}{fraction}");
        let magnitude: i128 = digits.parse().map_err(|_| "amount out of range")?;
        // Re-check the parsed value: leading zeros are harmless, but the number
        // itself must still fit.
        if magnitude.to_string().len() > MAX_AMOUNT_DIGITS {
            return Err("amount out of range");
        }
        let units = if trimmed.starts_with('-') {
            magnitude.checked_neg().ok_or("amount out of range")?
        } else {
            magnitude
        };
        Ok(Amount {
            units,
            scale: fraction.len() as u8,
        })
    }

    /// The canonical decimal text, keeping the recorded scale (`"12.30"` stays
    /// `"12.30"`).
    pub fn to_text(self) -> String {
        let magnitude = self.units.unsigned_abs();
        let divisor = 10u128.pow(self.scale as u32);
        let whole = magnitude / divisor;
        let fraction = magnitude % divisor;
        let mut text = String::new();
        if self.units < 0 {
            text.push('-');
        }
        text.push_str(&whole.to_string());
        if self.scale > 0 {
            text.push('.');
            let digits = fraction.to_string();
            for _ in 0..(self.scale as usize - digits.len()) {
                text.push('0');
            }
            text.push_str(&digits);
        }
        text
    }

    pub fn scale(self) -> u8 {
        self.scale
    }

    /// Remove insignificant trailing zeros from a computed value. Exact: no
    /// digit that carries information is dropped. Never applied to a source
    /// amount, whose recorded scale is preserved.
    pub fn trimmed(self) -> Amount {
        let mut amount = self;
        while amount.scale > 0 && amount.units % 10 == 0 {
            amount.units /= 10;
            amount.scale -= 1;
        }
        amount
    }

    pub fn is_zero(self) -> bool {
        self.units == 0
    }

    /// Exact addition. `None` means the sum would overflow the representation;
    /// it is never wrapped or rounded.
    pub fn checked_add(self, other: Amount) -> Option<Amount> {
        let scale = self.scale.max(other.scale);
        let left = self.units.checked_mul(pow10(scale - self.scale)?)?;
        let right = other.units.checked_mul(pow10(scale - other.scale)?)?;
        Some(Amount {
            units: left.checked_add(right)?,
            scale,
        })
    }

    /// Exact comparison across scales.
    pub fn checked_cmp(self, other: Amount) -> Option<Ordering> {
        let scale = self.scale.max(other.scale);
        let left = self.units.checked_mul(pow10(scale - self.scale)?)?;
        let right = other.units.checked_mul(pow10(scale - other.scale)?)?;
        Some(left.cmp(&right))
    }

    /// Divide by a positive integer, adding `extra_scale` decimal places and
    /// rounding half away from zero. Exact for a divisor of two, which is what
    /// a two-sample median needs; a mean is explicitly rounded and the report
    /// names the method.
    pub fn div_round(self, divisor: i128, extra_scale: u8) -> Option<Amount> {
        if divisor <= 0 {
            return None;
        }
        let scale = self.scale.checked_add(extra_scale)?;
        if scale > MAX_AMOUNT_SCALE {
            return None;
        }
        let scaled = self.units.checked_mul(pow10(extra_scale)?)?;
        let quotient = scaled / divisor;
        let remainder = scaled % divisor;
        let rounded = if remainder.unsigned_abs() * 2 >= divisor as u128 {
            if scaled < 0 {
                quotient.checked_sub(1)?
            } else {
                quotient.checked_add(1)?
            }
        } else {
            quotient
        };
        Some(Amount {
            units: rounded,
            scale,
        })
    }
}

// ---------------------------------------------------------------------------
// Sources
// ---------------------------------------------------------------------------

/// What kind of thing a candidate financial source actually is.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceClass {
    /// A provider returned the amount for this exact request.
    ProviderReported,
    /// The application stored an amount that was verified when it was written.
    StoredAmount,
    /// A public catalogue price, not a charge.
    PublicPriceList,
    /// A hard-coded or inferred figure.
    AppEstimate,
    /// Token counts: a usage measure, never money.
    TokenCount,
    /// Unstructured text that mentions money.
    FreeText,
    /// The field or table does not exist.
    Absent,
}

/// Where an amount would come from, and whether it may be used as actual cost.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceAudit {
    pub name: String,
    /// The module and field the audit looked at. Identifiers only: no paths,
    /// credentials or payloads.
    pub location: String,
    pub classification: SourceClass,
    /// The value is obtainable at runtime today.
    pub available: bool,
    /// The value can be tied to a specific job.
    pub attributable: bool,
    /// The value is a real charge the report may total.
    pub usable_for_actual_cost: bool,
    pub reason: String,
}

/// The audited candidate sources, in a fixed order. This is the whole audit:
/// every financial-looking value in the application appears here with the
/// reason it is or is not actual cost.
pub fn sources() -> Vec<SourceAudit> {
    vec![
        SourceAudit {
            name: "Stored job cost".into(),
            location: "jobs (all columns, migrations 001-024)".into(),
            classification: SourceClass::Absent,
            available: false,
            attributable: true,
            usable_for_actual_cost: false,
            reason: "No table or column stores an amount, a currency or a billing reference."
                .into(),
        },
        SourceAudit {
            name: "Provider usage response".into(),
            location: "llm.rs OpenAiUsage / AnthropicUsage / GeminiUsage, openrouter.rs OpenRouterChatUsage".into(),
            classification: SourceClass::TokenCount,
            available: true,
            attributable: false,
            usable_for_actual_cost: false,
            reason: "Only token counts are parsed. No amount is read, so no amount is stored, and the response is not kept against the job.".into(),
        },
        SourceAudit {
            name: "Model ranking cost hint".into(),
            location: "llm.rs ModelMetadata.cost_per_1m_tokens".into(),
            classification: SourceClass::AppEstimate,
            available: true,
            attributable: false,
            usable_for_actual_cost: false,
            reason: "A static approximate ranking hint; the module documents it as not billing data.".into(),
        },
        SourceAudit {
            name: "Catalogue pricing".into(),
            location: "openrouter.rs OpenRouterModel.pricing".into(),
            classification: SourceClass::PublicPriceList,
            available: true,
            attributable: false,
            usable_for_actual_cost: false,
            reason: "A public list price per token, used only to recognise free models. A price list is not a charge.".into(),
        },
        SourceAudit {
            name: "Job event text".into(),
            location: "job_events.message".into(),
            classification: SourceClass::FreeText,
            available: true,
            attributable: false,
            usable_for_actual_cost: false,
            reason: "Free-text progress and failure messages. Prose that mentions a cost is not a financial record.".into(),
        },
        SourceAudit {
            name: "Routing decision record".into(),
            location: "routing_decisions.record_json".into(),
            classification: SourceClass::Absent,
            available: true,
            attributable: true,
            usable_for_actual_cost: false,
            reason: "Records identities, outcome, confidence and evidence labels only; it carries no amount.".into(),
        },
    ]
}

/// What would have to change before actual cost could be reported. Additive
/// future work, deliberately not started in this phase.
pub fn future_requirements() -> Vec<String> {
    vec![
        "Capture the provider-reported amount from each provider's own usage response, per request, and keep it beside the job it paid for.".into(),
        "Store the currency with the amount and refuse to total an amount that has none.".into(),
        "Keep a stable record identifier so a replayed or re-imported charge can be recognised as the same charge.".into(),
        "Request usage accounting from providers that only return it on request; that changes the request shape and is out of scope for a read-only phase.".into(),
        "Local inference has no financial record. Pricing it from hardware, runtime or electricity would be an estimate and would stay out of actual cost.".into(),
    ]
}

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    /// The provider returned this amount for this request.
    ProviderReported,
    /// The application stored an amount it had already verified.
    VerifiedStoredCost,
    /// An estimate or price-list derivation: never actual cost.
    Estimated,
    /// A pre-schema record whose provenance is unknown.
    Legacy,
    /// The source itself could not be identified.
    Unknown,
}

impl CostSource {
    fn label(self) -> &'static str {
        match self {
            CostSource::ProviderReported => "provider_reported",
            CostSource::VerifiedStoredCost => "verified_stored_cost",
            CostSource::Estimated => "estimated",
            CostSource::Legacy => "legacy",
            CostSource::Unknown => "unknown",
        }
    }
}

/// One cost record, exactly as a source would hand it over. The amount stays
/// raw text so parsing, validation and rounding all happen in one place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CostRecord {
    /// The source's own stable identifier, when it has one.
    pub record_id: Option<String>,
    pub job_id: Option<String>,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    /// The amount as recorded by the source, e.g. `"0.0123"`.
    pub amount: String,
    /// The currency as recorded by the source, e.g. `"USD"`.
    pub currency: Option<String>,
    pub source: CostSource,
    /// The source says the charge exists but has not settled.
    pub pending: bool,
}

/// One job reduced to the fields cost attribution needs: no payload, no prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CostJob {
    pub job_id: String,
    pub task: String,
    pub status: String,
    /// The provider the job was created for, from its own stored record.
    pub provider_id: Option<String>,
    /// The model named at creation, when the request named one.
    pub model_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Report contract
// ---------------------------------------------------------------------------

/// How a job's cost evidence resolves. Every job lands in exactly one bucket.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CostBucket {
    /// A provider-reported or verified stored amount that reconciles with the job.
    Verified,
    /// Only an estimate or price-list figure exists.
    Estimated,
    /// The source says a charge exists but has not settled.
    Pending,
    /// Nothing exists for this job. Not zero.
    Missing,
    /// A record exists whose source classification is unknown.
    Unknown,
    /// The amount or its currency could not be used.
    Invalid,
    /// Records disagree about this job's amount.
    Conflicting,
    /// A record claims this job but its provider or model cannot be verified.
    Unattributable,
    /// Pre-schema evidence whose provenance is unknown.
    Legacy,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostPopulation {
    /// Every job row: the cost-analysis population.
    pub jobs: i64,
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub open: i64,
    pub with_verified_cost: i64,
    pub estimated: i64,
    pub pending: i64,
    pub missing: i64,
    pub unknown: i64,
    pub invalid: i64,
    pub conflicting: i64,
    pub unattributable: i64,
    pub legacy: i64,
    /// Cost records read, whatever their verdict.
    pub records: i64,
    pub buckets: Vec<BucketCount>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BucketCount {
    pub bucket: CostBucket,
    pub jobs: i64,
}

/// Why a coverage ratio is or is not a financial result.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CostCoverageState {
    /// No audited source can produce an actual amount at all. A ratio here
    /// would describe the missing feature, not the spending.
    NoSource,
    /// Nothing to analyse: no job rows.
    NoJobs,
    /// A source exists but the population is below the sample policy.
    InsufficientData,
    Complete,
    Low,
    Partial,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostCoverage {
    pub covered: i64,
    pub denominator: i64,
    pub ratio: Ratio,
    pub state: CostCoverageState,
    pub missing: i64,
    pub unknown: i64,
    pub invalid: i64,
    pub conflicting: i64,
    pub unattributable: i64,
    pub legacy: i64,
    pub pending: i64,
    pub estimated: i64,
    /// The denominator, stated in words so it cannot be misread.
    pub denominator_definition: String,
}

/// Verified actual cost for one currency. Currencies are never combined.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrencyTotal {
    pub currency: String,
    pub records: i64,
    pub jobs: i64,
    /// Exact decimal text, or `null` when the sum overflowed.
    pub total: Option<String>,
    pub scale: u8,
    pub overflowed: bool,
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrencyDistribution {
    pub currency: String,
    pub samples: i64,
    pub minimum: String,
    pub median: String,
    pub maximum: String,
    pub mean: String,
    pub method: String,
}

/// Cost per completed job, published only at the sample policy.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletedJobCost {
    pub currency: String,
    pub completed_jobs: i64,
    pub covered_completed_jobs: i64,
    pub total: Option<String>,
    pub per_completed_job: Option<String>,
    pub status: EvidenceLevel,
    pub denominator_definition: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostStratum {
    pub task: String,
    pub provider: Option<String>,
    /// `None` inside `by_model` is the genuine unknown-model bucket.
    pub model: Option<String>,
    pub jobs: i64,
    pub covered: i64,
    pub coverage: Ratio,
    pub totals: Vec<CurrencyTotal>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CostOutcome {
    Completed,
    Failed,
    Cancelled,
    Open,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeCost {
    pub outcome: CostOutcome,
    pub jobs: i64,
    pub covered: i64,
    pub coverage: Ratio,
    pub totals: Vec<CurrencyTotal>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostIntegrity {
    pub records: i64,
    pub duplicates: i64,
    pub conflicting_records: i64,
    pub conflicting_jobs: i64,
    pub invalid_amounts: i64,
    pub negative_amounts: i64,
    pub missing_currency: i64,
    pub unknown_currency: i64,
    pub missing_job_attribution: i64,
    pub deleted_job: i64,
    pub provider_attribution_uncertain: i64,
    pub model_attribution_uncertain: i64,
    pub pending_records: i64,
    pub estimated_records: i64,
    pub legacy_records: i64,
    pub unknown_source_records: i64,
    pub zero_amount_records: i64,
    pub overflowed_groups: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostReport {
    pub schema_version: u32,
    /// Statements the loader issued. Constant, so the report can be audited for
    /// N+1 behaviour without instrumenting SQLite.
    pub queries: u32,
    /// False when no audited source can produce an actual amount. Every total
    /// below is then absent by construction, not zero.
    pub source_available: bool,
    pub sources: Vec<SourceAudit>,
    pub population: CostPopulation,
    pub coverage: CostCoverage,
    /// Verified actual cost, one entry per currency.
    pub actual: Vec<CurrencyTotal>,
    /// Estimates, kept strictly apart and never added to `actual`.
    pub estimated: Vec<CurrencyTotal>,
    pub distribution: Vec<CurrencyDistribution>,
    pub per_completed_job: Vec<CompletedJobCost>,
    pub by_task: Vec<CostStratum>,
    pub by_provider: Vec<CostStratum>,
    pub by_model: Vec<CostStratum>,
    pub by_outcome: Vec<OutcomeCost>,
    pub integrity: CostIntegrity,
    pub future_requirements: Vec<String>,
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------
// Reconciliation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Verified,
    Estimated,
    Pending,
    Unknown,
    Invalid,
    Conflicting,
    Unattributable,
    Legacy,
    Duplicate,
    CurrencyMissing,
    CurrencyUnknown,
}

struct Check {
    identity: String,
    amount: Option<Amount>,
    currency: String,
    job: Option<usize>,
    source: CostSource,
    verdict: Verdict,
    reason: &'static str,
}

enum CurrencyState {
    Present(String),
    /// Present but not a currency code: reported as unknown, never totalled.
    Unknown,
    Missing,
}

/// A currency is reported exactly as recorded, upper-cased, when it looks like
/// a code. `XXX` is the ISO "no currency" marker and is unknown, not a
/// currency. Anything else is unknown and never totalled.
fn classify_currency(raw: Option<&str>) -> CurrencyState {
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return CurrencyState::Missing;
    };
    let upper = text.to_ascii_uppercase();
    let looks_like_code = upper.len() == 3 && upper.bytes().all(|byte| byte.is_ascii_alphabetic());
    if looks_like_code && upper != "XXX" {
        CurrencyState::Present(upper)
    } else {
        CurrencyState::Unknown
    }
}

fn check(record: &CostRecord, index: &BTreeMap<&str, usize>, jobs: &[CostJob]) -> Check {
    let mut check = Check {
        identity: String::new(),
        amount: None,
        currency: String::new(),
        job: None,
        source: record.source,
        verdict: Verdict::Invalid,
        reason: "",
    };

    // The job is resolved first: a record that fails validation is still
    // evidence about the job it claims, and that job must not look like a job
    // with no record at all.
    let Some(job_id) = record.job_id.as_deref() else {
        check.verdict = Verdict::Unattributable;
        check.reason = NO_JOB;
        return check;
    };
    let Some(&position) = index.get(job_id) else {
        check.verdict = Verdict::Unattributable;
        check.reason = DELETED_JOB;
        return check;
    };
    let job = &jobs[position];
    check.job = Some(position);

    // A negative amount has no supporting credit semantics in this
    // application, so it is rejected rather than silently ignored or abs()'d.
    if record.amount.trim().starts_with('-') {
        check.reason = "negative amount";
        return check;
    }
    let amount = match Amount::parse(&record.amount) {
        Ok(amount) => amount,
        Err(reason) => {
            check.reason = reason;
            return check;
        }
    };
    check.amount = Some(amount);

    let currency = match classify_currency(record.currency.as_deref()) {
        CurrencyState::Present(code) => code,
        CurrencyState::Unknown => {
            check.verdict = Verdict::CurrencyUnknown;
            check.reason = "currency is not a currency code";
            return check;
        }
        CurrencyState::Missing => {
            check.verdict = Verdict::CurrencyMissing;
            check.reason = "no currency recorded";
            return check;
        }
    };
    check.currency = currency.clone();

    // Attribution is verified against the job's own stored record, never
    // against a display label or the current registry.
    match (record.provider_id.as_deref(), job.provider_id.as_deref()) {
        (None, _) => {}
        (Some(recorded), Some(stored)) if recorded == stored => {}
        (Some(_), _) => {
            check.verdict = Verdict::Unattributable;
            check.reason = PROVIDER_UNVERIFIED;
            return check;
        }
    }
    match (record.model_id.as_deref(), job.model_id.as_deref()) {
        (None, _) => {}
        (Some(recorded), Some(stored)) if recorded == stored => {}
        (Some(_), _) => {
            check.verdict = Verdict::Unattributable;
            check.reason = MODEL_UNVERIFIED;
            return check;
        }
    }

    match record.source {
        CostSource::Estimated => {
            check.verdict = Verdict::Estimated;
            check.reason = "estimate, not actual cost";
            return check;
        }
        CostSource::Legacy => {
            check.verdict = Verdict::Legacy;
            check.reason = "pre-schema record";
            return check;
        }
        CostSource::Unknown => {
            check.verdict = Verdict::Unknown;
            check.reason = "source not identified";
            return check;
        }
        CostSource::ProviderReported | CostSource::VerifiedStoredCost => {}
    }

    if record.pending {
        check.verdict = Verdict::Pending;
        check.reason = "charge not settled";
        return check;
    }

    check.verdict = Verdict::Verified;
    check.identity = match record.record_id.as_deref() {
        Some(id) => format!("id:{id}"),
        None => format!(
            "natural:{job_id}|{currency}|{}|{}|{}|{}",
            record.provider_id.as_deref().unwrap_or("-"),
            record.model_id.as_deref().unwrap_or("-"),
            amount.to_text(),
            record.source.label(),
        ),
    };
    check
}

#[derive(Default)]
struct CurrencyAcc {
    total: Option<Amount>,
    overflowed: bool,
    records: i64,
    jobs: BTreeSet<String>,
    sources: BTreeSet<&'static str>,
}

impl CurrencyAcc {
    fn add(&mut self, amount: Amount, job: &str, source: CostSource) {
        self.records += 1;
        self.jobs.insert(job.to_string());
        self.sources.insert(source.label());
        if self.overflowed {
            return;
        }
        self.total = match self.total {
            None => Some(amount),
            Some(total) => match total.checked_add(amount) {
                Some(sum) => Some(sum),
                None => {
                    self.overflowed = true;
                    None
                }
            },
        };
    }

    fn finish(self, currency: &str) -> CurrencyTotal {
        CurrencyTotal {
            currency: currency.to_string(),
            records: self.records,
            jobs: self.jobs.len() as i64,
            total: self.total.map(Amount::to_text),
            scale: self.total.map(Amount::scale).unwrap_or(0),
            overflowed: self.overflowed,
            sources: self.sources.into_iter().map(str::to_string).collect(),
        }
    }
}

#[derive(Default)]
struct CompletedAcc {
    total: Option<Amount>,
    overflowed: bool,
    covered: BTreeSet<String>,
}

impl CompletedAcc {
    fn add(&mut self, amount: Amount, job: &str) {
        self.covered.insert(job.to_string());
        if self.overflowed {
            return;
        }
        self.total = match self.total {
            None => Some(amount),
            Some(total) => match total.checked_add(amount) {
                Some(sum) => Some(sum),
                None => {
                    self.overflowed = true;
                    None
                }
            },
        };
    }
}

#[derive(Default)]
struct StratumAcc {
    jobs: i64,
    covered: BTreeSet<String>,
    totals: BTreeMap<String, CurrencyAcc>,
}

impl StratumAcc {
    fn finish(self, task: String, provider: Option<String>, model: Option<String>) -> CostStratum {
        let covered = self.covered.len() as i64;
        CostStratum {
            task,
            provider,
            model,
            jobs: self.jobs,
            covered,
            coverage: share(covered, self.jobs),
            totals: self
                .totals
                .into_iter()
                .map(|(currency, acc)| acc.finish(&currency))
                .collect(),
        }
    }
}

#[derive(Default)]
struct JobState {
    verified: bool,
    estimated: bool,
    pending: bool,
    unknown: bool,
    invalid: bool,
    conflicting: bool,
    unattributable: bool,
    legacy: bool,
}

/// The shared ratio shape, with the same sample policy as the rest of the
/// report: a zero denominator is `null`, never 0 %.
fn share(numerator: i64, denominator: i64) -> Ratio {
    let level = cost_level(denominator);
    Ratio {
        numerator,
        denominator,
        percent: (denominator > 0)
            .then(|| ((numerator as f64 / denominator as f64) * 100.0).round() as u32),
        level,
    }
}

fn cost_level(samples: i64) -> EvidenceLevel {
    if samples < MIN_SAMPLE {
        EvidenceLevel::Insufficient
    } else if samples < USABLE_SAMPLE {
        EvidenceLevel::Preliminary
    } else {
        EvidenceLevel::Usable
    }
}

fn sorted_amounts(values: &[Amount]) -> Option<Vec<Amount>> {
    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.checked_cmp(*right).unwrap_or(Ordering::Equal));
    // Parsing bounds the magnitude and scale, so a comparison can never
    // overflow here; if it somehow did, a distribution would be a lie.
    if sorted
        .windows(2)
        .any(|pair| pair[0].checked_cmp(pair[1]).is_none())
    {
        return None;
    }
    Some(sorted)
}

/// The audited record set. The store cannot produce a cost record: nothing
/// writes an amount. Named, not hidden, so the loader's single empty input is
/// visible at the call site.
pub const RECORDED_COST_RECORDS: &[CostRecord] = &[];

/// Build the whole report from job rows and cost records. Pure: the same inputs
/// produce byte-identical reports, with every map emitted in key order.
pub fn build(jobs: &[CostJob], records: &[CostRecord]) -> CostReport {
    let sources = sources();
    // A record can only exist if some source produced it, so a non-empty input
    // is itself evidence that a source is available.
    let source_available =
        sources.iter().any(|source| source.usable_for_actual_cost) || !records.is_empty();

    let index: BTreeMap<&str, usize> = jobs
        .iter()
        .enumerate()
        .map(|(position, job)| (job.job_id.as_str(), position))
        .collect();

    let mut checks: Vec<Check> = records
        .iter()
        .map(|record| check(record, &index, jobs))
        .collect();

    let mut integrity = CostIntegrity {
        records: records.len() as i64,
        ..Default::default()
    };

    // Duplicates: the same identity repeated. The first occurrence wins; a
    // repeated identity that disagrees is a conflict, and both sides are
    // excluded rather than one being chosen silently.
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for position in 0..checks.len() {
        if !matches!(
            checks[position].verdict,
            Verdict::Verified | Verdict::Estimated
        ) {
            continue;
        }
        let key = checks[position].identity.clone();
        if key.is_empty() {
            continue;
        }
        match seen.get(&key).copied() {
            Some(first) => {
                let same_amount = checks[first].amount == checks[position].amount;
                let same_currency = checks[first].currency == checks[position].currency;
                if same_amount && same_currency {
                    checks[position].verdict = Verdict::Duplicate;
                } else {
                    checks[first].verdict = Verdict::Conflicting;
                    checks[position].verdict = Verdict::Conflicting;
                }
            }
            None => {
                seen.insert(key, position);
            }
        }
    }

    // Conflicts: two records for one job in one currency that disagree about the
    // amount. The whole job/currency group is excluded from verified totals.
    let mut amounts_by_group: BTreeMap<(usize, String), BTreeSet<String>> = BTreeMap::new();
    for entry in &checks {
        if !matches!(entry.verdict, Verdict::Verified | Verdict::Estimated) {
            continue;
        }
        if let (Some(job), Some(amount)) = (entry.job, entry.amount) {
            amounts_by_group
                .entry((job, entry.currency.clone()))
                .or_default()
                .insert(amount.to_text());
        }
    }
    let conflicted: BTreeSet<(usize, String)> = amounts_by_group
        .into_iter()
        .filter(|(_, amounts)| amounts.len() > 1)
        .map(|(key, _)| key)
        .collect();
    for entry in &mut checks {
        if !matches!(entry.verdict, Verdict::Verified | Verdict::Estimated) {
            continue;
        }
        if entry
            .job
            .is_some_and(|job| conflicted.contains(&(job, entry.currency.clone())))
        {
            entry.verdict = Verdict::Conflicting;
        }
    }

    // Population and per-job state, seeded before the records are folded in.
    let mut population = CostPopulation {
        jobs: jobs.len() as i64,
        ..Default::default()
    };
    let mut job_state: Vec<JobState> = (0..jobs.len()).map(|_| JobState::default()).collect();
    let mut by_task: BTreeMap<String, StratumAcc> = BTreeMap::new();
    let mut by_provider: BTreeMap<(String, String), StratumAcc> = BTreeMap::new();
    let mut by_model: BTreeMap<(String, String, Option<String>), StratumAcc> = BTreeMap::new();
    let mut by_outcome: BTreeMap<CostOutcome, StratumAcc> = BTreeMap::new();

    for job in jobs {
        match job.status.as_str() {
            "completed" => population.completed += 1,
            "failed" => population.failed += 1,
            "cancelled" => population.cancelled += 1,
            _ => population.open += 1,
        }
        by_task.entry(job.task.clone()).or_default().jobs += 1;
        if let Some(provider) = &job.provider_id {
            by_provider
                .entry((job.task.clone(), provider.clone()))
                .or_default()
                .jobs += 1;
            by_model
                .entry((job.task.clone(), provider.clone(), job.model_id.clone()))
                .or_default()
                .jobs += 1;
        }
        by_outcome.entry(outcome_of(&job.status)).or_default().jobs += 1;
    }

    let mut actual: BTreeMap<String, CurrencyAcc> = BTreeMap::new();
    let mut estimated: BTreeMap<String, CurrencyAcc> = BTreeMap::new();
    let mut samples: BTreeMap<String, Vec<Amount>> = BTreeMap::new();
    let mut completed: BTreeMap<String, CompletedAcc> = BTreeMap::new();

    for entry in &checks {
        match entry.verdict {
            Verdict::Duplicate => integrity.duplicates += 1,
            Verdict::Conflicting => {
                integrity.conflicting_records += 1;
                if let Some(job) = entry.job {
                    job_state[job].conflicting = true;
                }
            }
            Verdict::Invalid => {
                integrity.invalid_amounts += 1;
                if entry.reason == "negative amount" {
                    integrity.negative_amounts += 1;
                }
                if let Some(job) = entry.job {
                    job_state[job].invalid = true;
                }
            }
            Verdict::CurrencyMissing => {
                integrity.missing_currency += 1;
                if let Some(job) = entry.job {
                    job_state[job].invalid = true;
                }
            }
            Verdict::CurrencyUnknown => {
                integrity.unknown_currency += 1;
                if let Some(job) = entry.job {
                    job_state[job].invalid = true;
                }
            }
            Verdict::Unattributable => {
                match entry.reason {
                    NO_JOB => integrity.missing_job_attribution += 1,
                    DELETED_JOB => integrity.deleted_job += 1,
                    PROVIDER_UNVERIFIED => integrity.provider_attribution_uncertain += 1,
                    MODEL_UNVERIFIED => integrity.model_attribution_uncertain += 1,
                    _ => {}
                }
                if let Some(job) = entry.job {
                    job_state[job].unattributable = true;
                }
            }
            Verdict::Unknown => {
                integrity.unknown_source_records += 1;
                if let Some(job) = entry.job {
                    job_state[job].unknown = true;
                }
            }
            Verdict::Legacy => {
                integrity.legacy_records += 1;
                if let Some(job) = entry.job {
                    job_state[job].legacy = true;
                }
            }
            Verdict::Pending => {
                integrity.pending_records += 1;
                if let Some(job) = entry.job {
                    job_state[job].pending = true;
                }
            }
            Verdict::Estimated => {
                integrity.estimated_records += 1;
                if let Some(job) = entry.job {
                    job_state[job].estimated = true;
                }
                if let (Some(job), Some(amount), Some(currency)) =
                    (entry.job, entry.amount, non_empty(&entry.currency))
                {
                    estimated.entry(currency).or_default().add(
                        amount,
                        &jobs[job].job_id,
                        entry.source,
                    );
                }
            }
            Verdict::Verified => {
                // A verified record must have an amount and a job: `check`
                // only reaches this verdict with both.
                let (Some(job), Some(amount), Some(currency)) =
                    (entry.job, entry.amount, non_empty(&entry.currency))
                else {
                    integrity.invalid_amounts += 1;
                    continue;
                };
                if amount.is_zero() {
                    integrity.zero_amount_records += 1;
                }
                let job_row = &jobs[job];
                job_state[job].verified = true;
                actual.entry(currency.clone()).or_default().add(
                    amount,
                    &job_row.job_id,
                    entry.source,
                );
                samples.entry(currency.clone()).or_default().push(amount);
                by_task
                    .entry(job_row.task.clone())
                    .or_default()
                    .covered
                    .insert(job_row.job_id.clone());
                if let Some(provider) = &job_row.provider_id {
                    by_provider
                        .entry((job_row.task.clone(), provider.clone()))
                        .or_default()
                        .covered
                        .insert(job_row.job_id.clone());
                    by_model
                        .entry((
                            job_row.task.clone(),
                            provider.clone(),
                            job_row.model_id.clone(),
                        ))
                        .or_default()
                        .covered
                        .insert(job_row.job_id.clone());
                }
                by_outcome
                    .entry(outcome_of(&job_row.status))
                    .or_default()
                    .covered
                    .insert(job_row.job_id.clone());
                for stratum in [
                    Some(
                        by_task
                            .entry(job_row.task.clone())
                            .or_default()
                            .totals
                            .entry(currency.clone())
                            .or_default(),
                    ),
                    job_row.provider_id.as_ref().map(|provider| {
                        by_provider
                            .entry((job_row.task.clone(), provider.clone()))
                            .or_default()
                            .totals
                            .entry(currency.clone())
                            .or_default()
                    }),
                    job_row.provider_id.as_ref().map(|provider| {
                        by_model
                            .entry((
                                job_row.task.clone(),
                                provider.clone(),
                                job_row.model_id.clone(),
                            ))
                            .or_default()
                            .totals
                            .entry(currency.clone())
                            .or_default()
                    }),
                    Some(
                        by_outcome
                            .entry(outcome_of(&job_row.status))
                            .or_default()
                            .totals
                            .entry(currency.clone())
                            .or_default(),
                    ),
                ]
                .into_iter()
                .flatten()
                {
                    stratum.add(amount, &job_row.job_id, entry.source);
                }
                if job_row.status == "completed" {
                    completed
                        .entry(currency)
                        .or_default()
                        .add(amount, &job_row.job_id);
                }
            }
        }
    }

    // Job buckets, in a fixed precedence: a job never appears in two buckets.
    for state in &job_state {
        if state.conflicting {
            population.conflicting += 1;
        } else if state.invalid {
            population.invalid += 1;
        } else if state.unattributable {
            population.unattributable += 1;
        } else if state.unknown {
            population.unknown += 1;
        } else if state.legacy {
            population.legacy += 1;
        } else if state.pending {
            population.pending += 1;
        } else if state.estimated {
            population.estimated += 1;
        } else if state.verified {
            population.with_verified_cost += 1;
        } else {
            population.missing += 1;
        }
    }
    population.buckets = [
        (CostBucket::Verified, population.with_verified_cost),
        (CostBucket::Estimated, population.estimated),
        (CostBucket::Pending, population.pending),
        (CostBucket::Missing, population.missing),
        (CostBucket::Unknown, population.unknown),
        (CostBucket::Invalid, population.invalid),
        (CostBucket::Conflicting, population.conflicting),
        (CostBucket::Unattributable, population.unattributable),
        (CostBucket::Legacy, population.legacy),
    ]
    .into_iter()
    .map(|(bucket, jobs)| BucketCount { bucket, jobs })
    .collect();

    integrity.conflicting_jobs = job_state.iter().filter(|state| state.conflicting).count() as i64;

    let covered = population.with_verified_cost;
    let denominator = population.jobs;
    let state = if !source_available {
        CostCoverageState::NoSource
    } else if denominator == 0 {
        CostCoverageState::NoJobs
    } else if denominator < MIN_SAMPLE {
        CostCoverageState::InsufficientData
    } else if covered == denominator {
        CostCoverageState::Complete
    } else if covered * 2 < denominator {
        CostCoverageState::Low
    } else {
        CostCoverageState::Partial
    };
    let coverage = CostCoverage {
        covered,
        denominator,
        ratio: share(covered, denominator),
        state,
        missing: population.missing,
        unknown: population.unknown,
        invalid: population.invalid,
        conflicting: population.conflicting,
        unattributable: population.unattributable,
        legacy: population.legacy,
        pending: population.pending,
        estimated: population.estimated,
        denominator_definition: "Every job row in the store: each job is a unit of work that could have incurred a provider charge. No job is excluded, and a job with no record counts against coverage.".into(),
    };

    let mut distribution = Vec::new();
    for (currency, values) in &samples {
        let Some(distribution_values) = sorted_amounts(values) else {
            integrity.overflowed_groups += 1;
            continue;
        };
        if (distribution_values.len() as i64) < MIN_SAMPLE {
            continue;
        }
        let middle = distribution_values.len() / 2;
        let median = if distribution_values.len() % 2 == 1 {
            Some(distribution_values[middle])
        } else {
            match (
                distribution_values[middle - 1].checked_add(distribution_values[middle]),
                distribution_values[middle - 1].checked_cmp(distribution_values[middle]),
            ) {
                (Some(sum), Some(_)) => sum.div_round(2, 1).map(Amount::trimmed),
                _ => None,
            }
        };
        let Some(median) = median else {
            integrity.overflowed_groups += 1;
            continue;
        };
        let mut total = Amount::ZERO;
        let mut overflowed = false;
        for value in &distribution_values {
            match total.checked_add(*value) {
                Some(sum) => total = sum,
                None => {
                    overflowed = true;
                    break;
                }
            }
        }
        if overflowed {
            integrity.overflowed_groups += 1;
            continue;
        }
        let Some(mean) = total.div_round(distribution_values.len() as i128, 2) else {
            integrity.overflowed_groups += 1;
            continue;
        };
        distribution.push(CurrencyDistribution {
            currency: currency.clone(),
            samples: distribution_values.len() as i64,
            minimum: distribution_values[0].to_text(),
            median: median.to_text(),
            maximum: distribution_values[distribution_values.len() - 1].to_text(),
            mean: mean.trimmed().to_text(),
            method: "exact decimal; median by position, mean rounded half away from zero to two extra decimal places".into(),
        });
    }

    let per_completed_job = completed
        .into_iter()
        .map(|(currency, acc)| {
            let covered = acc.covered.len() as i64;
            let per_job = (covered >= MIN_SAMPLE)
                .then(|| acc.total.and_then(|total| total.div_round(covered as i128, 2)))
                .flatten();
            CompletedJobCost {
                currency,
                completed_jobs: population.completed,
                covered_completed_jobs: covered,
                total: acc.total.map(Amount::to_text),
                per_completed_job: per_job.map(|amount| amount.trimmed().to_text()),
                status: cost_level(covered),
                denominator_definition: "Completed jobs with a verified actual cost record. Completed jobs without one are not treated as free and are excluded from this denominator.".into(),
            }
        })
        .collect();

    let actual = actual
        .into_iter()
        .map(|(currency, acc)| acc.finish(&currency))
        .collect::<Vec<_>>();
    let estimated = estimated
        .into_iter()
        .map(|(currency, acc)| acc.finish(&currency))
        .collect::<Vec<_>>();

    let by_task = by_task
        .into_iter()
        .map(|(task, acc)| acc.finish(task, None, None))
        .collect();
    let by_provider = by_provider
        .into_iter()
        .map(|((task, provider), acc)| acc.finish(task, Some(provider), None))
        .collect();
    let by_model = by_model
        .into_iter()
        .map(|((task, provider, model), acc)| acc.finish(task, Some(provider), model))
        .collect();
    let by_outcome = by_outcome
        .into_iter()
        .map(|(outcome, acc)| OutcomeCost {
            outcome,
            jobs: acc.jobs,
            covered: acc.covered.len() as i64,
            coverage: share(acc.covered.len() as i64, acc.jobs),
            totals: acc
                .totals
                .into_iter()
                .map(|(currency, totals)| totals.finish(&currency))
                .collect(),
        })
        .collect();

    let mut notes = vec![
        "A missing cost is not a zero cost: a job without a record is counted as missing, never as free.".to_string(),
        "Amounts are only summed inside one currency. Nothing is converted and no exchange rate is used.".to_string(),
        "Estimates and price-list figures are reported separately and never added to actual cost.".to_string(),
        "Local inference has no financial record; its cost is unknown, not zero.".to_string(),
        format!("A money statistic is published only at {MIN_SAMPLE} verified samples, and a zero denominator is never shown as 0%."),
    ];
    if !source_available {
        notes.push("Actual cost data unavailable — no verified financial records exist in the current evidence.".into());
        notes.push("No stored field, provider response or job record carries an amount, so no total is absent because of a reporting choice: nothing was captured.".into());
    }
    if records.is_empty() {
        notes.push("The store holds no cost record at all; every total is therefore unavailable rather than zero.".into());
    }
    if integrity.conflicting_records > 0 {
        notes.push(format!(
            "{} record(s) disagree about a job's amount; the whole job/currency group is excluded from verified totals.",
            integrity.conflicting_records
        ));
    }
    if integrity.duplicates > 0 {
        notes.push(format!(
            "{} duplicate record(s) were not summed: the first occurrence stands.",
            integrity.duplicates
        ));
    }
    if jobs.iter().all(|job| job.provider_id.is_none()) && !jobs.is_empty() {
        notes.push(
            "No job names a provider in its own record, so no provider or model cost stratum exists."
                .into(),
        );
    }

    CostReport {
        schema_version: COST_SCHEMA_VERSION,
        queries: COST_QUERY_COUNT,
        source_available,
        sources,
        population,
        coverage,
        actual,
        estimated,
        distribution,
        per_completed_job,
        by_task,
        by_provider,
        by_model,
        by_outcome,
        integrity,
        future_requirements: future_requirements(),
        notes,
    }
}

fn non_empty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

fn outcome_of(status: &str) -> CostOutcome {
    match status {
        "completed" => CostOutcome::Completed,
        "failed" => CostOutcome::Failed,
        "cancelled" => CostOutcome::Cancelled,
        _ => CostOutcome::Open,
    }
}

/// Read every job in one bounded query (provider and model are extracted inside
/// SQLite, so no payload enters memory) and build the report over the audited,
/// empty cost record set. One query, independent of job count.
pub fn report(project: &ProjectState) -> Result<CostReport, rusqlite::Error> {
    let jobs = {
        let db = project.db.lock().unwrap();
        let mut statement = db.prepare(
            "SELECT j.job_id, j.job_type, j.status,
                    json_extract(j.payload_json, '$.providerId'),
                    json_extract(a.record_json, '$.modelId'),
                    d.task_category
               FROM jobs j
               LEFT JOIN job_resource_admissions a ON a.job_id = j.job_id
               LEFT JOIN routing_decisions d ON d.job_id = j.job_id
              ORDER BY j.created_at_ms ASC, j.job_id ASC",
        )?;
        let rows = statement.query_map([], |row| {
            let job_type: String = row.get(1)?;
            let task: Option<String> = row.get(5)?;
            Ok(CostJob {
                job_id: row.get(0)?,
                // The linked decision's category is authoritative when it
                // exists; otherwise the job type is the honest label.
                task: task.unwrap_or(job_type),
                status: row.get(2)?,
                provider_id: row.get(3)?,
                model_id: row.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    Ok(build(&jobs, RECORDED_COST_RECORDS))
}

#[cfg(test)]
mod tests;
