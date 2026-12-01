//! Models, quota, token usage, and model errors. No allocation.
//!
//! Two models exist:
//! - `on-device`: Apple's system model. Runs locally. No quota.
//! - `pcc`: Private Cloud Compute (macOS 27+). Runs on Apple servers, has a
//!   larger context, and a usage quota that Apple sets.
//!
//! The Swift bridge reports state as JSON; this module reads it in place.

use crate::json::{self, JStr, Val, Writer};
use crate::sink::{self, Full, Sink};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelId {
    OnDevice,
    Pcc,
}

impl ModelId {
    pub const ALL: [ModelId; 2] = [ModelId::OnDevice, ModelId::Pcc];

    pub fn name(self) -> &'static str {
        match self {
            ModelId::OnDevice => "on-device",
            ModelId::Pcc => "pcc",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            ModelId::OnDevice => "On-device model",
            ModelId::Pcc => "Private Cloud Compute",
        }
    }
}

/// What the user asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Fixed(ModelId),
    /// Private Cloud Compute while quota remains, else on-device.
    Auto,
}

impl Choice {
    pub const ALL: [Choice; 3] = [
        Choice::Fixed(ModelId::OnDevice),
        Choice::Fixed(ModelId::Pcc),
        Choice::Auto,
    ];

    pub fn parse(s: &str) -> Option<Choice> {
        match s {
            "on-device" | "ondevice" | "local" | "system" => Some(Choice::Fixed(ModelId::OnDevice)),
            "pcc" | "cloud" | "private-cloud-compute" => Some(Choice::Fixed(ModelId::Pcc)),
            "auto" => Some(Choice::Auto),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Choice::Fixed(m) => m.name(),
            Choice::Auto => "auto",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaStatus {
    /// No quota (the on-device model).
    Unlimited,
    BelowLimit,
    ApproachingLimit,
    LimitReached,
    Unknown,
}

impl QuotaStatus {
    fn parse(s: Option<JStr<'_>>) -> QuotaStatus {
        let Some(s) = s else { return QuotaStatus::Unknown };
        [
            QuotaStatus::Unlimited,
            QuotaStatus::BelowLimit,
            QuotaStatus::ApproachingLimit,
            QuotaStatus::LimitReached,
        ]
        .into_iter()
        .find(|q| s.is(q.name()))
        .unwrap_or(QuotaStatus::Unknown)
    }

    pub fn name(self) -> &'static str {
        match self {
            QuotaStatus::Unlimited => "unlimited",
            QuotaStatus::BelowLimit => "below_limit",
            QuotaStatus::ApproachingLimit => "approaching_limit",
            QuotaStatus::LimitReached => "limit_reached",
            QuotaStatus::Unknown => "unknown",
        }
    }

    fn describe(self) -> &'static str {
        match self {
            QuotaStatus::Unlimited => "no quota (runs on this Mac)",
            QuotaStatus::BelowLimit => "below limit",
            QuotaStatus::ApproachingLimit => "approaching the limit",
            QuotaStatus::LimitReached => "limit reached",
            QuotaStatus::Unknown => "unknown",
        }
    }

    /// True when the user should hear about it.
    pub fn is_warning(self) -> bool {
        matches!(self, QuotaStatus::ApproachingLimit | QuotaStatus::LimitReached)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    pub status: QuotaStatus,
    /// When the quota resets, in Unix seconds.
    pub reset: Option<i64>,
    /// Apple offers a way to ask for a higher limit.
    pub can_request_increase: bool,
}

impl Quota {
    pub fn put_description(&self, s: &mut dyn Sink) -> Result<(), Full> {
        s.put(self.status.describe())?;
        if let Some(r) = self.reset {
            s.put(", resets ")?;
            crate::time::put_iso8601(s, r)?;
        }
        if self.can_request_increase {
            s.put(", a higher limit can be requested")?;
        }
        Ok(())
    }

    pub fn write(&self, w: &mut Writer<'_>) {
        w.obj()
            .kv("status", self.status.name())
            .key("canRequestIncrease")
            .bool(self.can_request_increase);
        if let Some(r) = self.reset {
            w.key("resetEpoch").int(r);
            w.key("resetDate").str_with(|s| crate::time::put_iso8601(s, r));
        }
        w.end_obj();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelInfo<'a> {
    pub id: ModelId,
    pub available: bool,
    pub reason: Option<JStr<'a>>,
    pub context_size: Option<u64>,
    pub quota: Quota,
}

impl ModelInfo<'_> {
    /// Can take a request now.
    pub fn usable(&self) -> bool {
        self.available && self.quota.status != QuotaStatus::LimitReached
    }

    pub fn put_description(&self, s: &mut dyn Sink) -> Result<(), Full> {
        s.put(self.id.title())?;
        s.put(" [")?;
        s.put(self.id.name())?;
        s.put("]: ")?;
        if self.available {
            s.put("available")?;
        } else {
            s.put("unavailable (")?;
            match &self.reason {
                Some(r) => r.decode_into(s)?,
                None => s.put("unknown reason")?,
            }
            s.put(")")?;
        }
        if let Some(c) = self.context_size {
            s.put(", ")?;
            sink::put_u64(s, c)?;
            s.put(" tokens of context")?;
        }
        s.put("; quota: ")?;
        self.quota.put_description(s)
    }

    pub fn write(&self, w: &mut Writer<'_>) {
        w.obj()
            .kv("id", self.id.name())
            .kv("name", self.id.title())
            .key("available")
            .bool(self.available);
        w.key("quota");
        self.quota.write(w);
        if let Some(r) = self.reason {
            w.key("reason").jstr(r);
        }
        if let Some(c) = self.context_size {
            w.key("contextSize").int(i64::try_from(c).unwrap_or(i64::MAX));
        }
        w.end_obj();
    }
}

fn non_empty(s: Option<JStr<'_>>) -> Option<JStr<'_>> {
    s.filter(|x| !x.is_empty())
}

fn model_from(m: Val<'_>) -> Option<ModelInfo<'_>> {
    let id = ModelId::ALL.into_iter().find(|id| m.str_is("id", id.name()))?;
    let q = m.get("quota");
    Some(ModelInfo {
        id,
        available: m.get("available").and_then(|v| v.as_bool()).unwrap_or(false),
        reason: non_empty(m.str_at("reason")),
        context_size: m
            .get("contextSize")
            .and_then(|v| v.as_i64())
            .and_then(|c| u64::try_from(c).ok()),
        quota: Quota {
            status: QuotaStatus::parse(q.and_then(|q| q.str_at("status"))),
            reset: q.and_then(|q| q.get("resetEpoch")).and_then(|v| v.as_i64()),
            can_request_increase: q
                .and_then(|q| q.get("canRequestIncrease"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
    })
}

/// The models in a bridge report. Unknown ids and invalid JSON give nothing.
pub fn parse_models(report: &str) -> impl Iterator<Item = ModelInfo<'_>> {
    json::parse(report)
        .ok()
        .into_iter()
        .flat_map(|v| v.items())
        .filter_map(model_from)
}

pub fn find(report: &str, id: ModelId) -> Option<ModelInfo<'_>> {
    parse_models(report).find(|m| m.id == id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickError {
    /// The model is available but out of quota.
    OutOfQuota(ModelId),
    /// The model cannot run here.
    Unavailable(ModelId),
    NoModel,
}

impl PickError {
    pub fn put_description(&self, report: &str, s: &mut dyn Sink) -> Result<(), Full> {
        match *self {
            PickError::OutOfQuota(id) => {
                s.put(id.title())?;
                s.put(": quota ")?;
                match find(report, id) {
                    Some(m) => m.quota.put_description(s),
                    None => s.put("unknown"),
                }
            }
            PickError::Unavailable(id) => {
                s.put(id.title())?;
                s.put(" is unavailable")?;
                if let Some(r) = find(report, id).and_then(|m| m.reason) {
                    s.put(" (")?;
                    r.decode_into(s)?;
                    s.put(")")?;
                }
                Ok(())
            }
            PickError::NoModel => s.put("no model is available"),
        }
    }
}

/// Picks the model to use. `Auto` prefers Private Cloud Compute while it has quota.
/// `blocked` models are treated as unavailable (for example after an entitlement error).
pub fn pick(choice: Choice, report: &str, blocked: &[ModelId]) -> Result<ModelId, PickError> {
    pick_with(choice, |id| find(report, id), blocked)
}

/// [`pick`] with any way to look up a model.
pub fn pick_with<'a>(
    choice: Choice,
    lookup: impl Fn(ModelId) -> Option<ModelInfo<'a>>,
    blocked: &[ModelId],
) -> Result<ModelId, PickError> {
    let usable = |id: ModelId| !blocked.contains(&id) && lookup(id).is_some_and(|m| m.usable());
    match choice {
        Choice::Fixed(id) if usable(id) => Ok(id),
        Choice::Fixed(id) => match lookup(id) {
            Some(m) if m.available && !blocked.contains(&id) => Err(PickError::OutOfQuota(id)),
            _ => Err(PickError::Unavailable(id)),
        },
        Choice::Auto => [ModelId::Pcc, ModelId::OnDevice]
            .into_iter()
            .find(|id| usable(*id))
            .ok_or(PickError::NoModel),
    }
}

/// Token usage of one session, as far as the OS reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: Option<u64>,
    pub cached: Option<u64>,
    pub output: Option<u64>,
    pub reasoning: Option<u64>,
    /// Tokens the conversation takes in the context window now (on-device only).
    pub context_used: Option<u64>,
}

impl Usage {
    pub fn parse(text: &str) -> Usage {
        let Ok(v) = json::parse(text) else {
            return Usage::default();
        };
        let n = |k: &str| v.get(k).and_then(|x| x.as_i64()).and_then(|x| u64::try_from(x).ok());
        Usage {
            input: n("inputTokens"),
            cached: n("cachedTokens"),
            output: n("outputTokens"),
            reasoning: n("reasoningTokens"),
            context_used: n("contextUsed"),
        }
    }

    /// Best estimate of the context in use.
    pub fn used(&self) -> Option<u64> {
        self.context_used.or(match (self.input, self.output) {
            (Some(i), Some(o)) => Some(i.saturating_add(o)),
            _ => None,
        })
    }

    pub fn put_description(&self, s: &mut dyn Sink) -> Result<(), Full> {
        let mut any = false;
        if let Some(c) = self.context_used {
            sink::put_u64(s, c)?;
            s.put(" tokens in context")?;
            any = true;
        }
        if let Some(i) = self.input {
            if any {
                s.put(", ")?;
            }
            sink::put_u64(s, i)?;
            s.put(" input (")?;
            sink::put_u64(s, self.cached.unwrap_or(0))?;
            s.put(" cached)")?;
            any = true;
        }
        if let Some(o) = self.output {
            if any {
                s.put(", ")?;
            }
            sink::put_u64(s, o)?;
            s.put(" output")?;
            any = true;
        }
        if !any {
            s.put("not reported by this macOS version")?;
        }
        Ok(())
    }

    pub fn write(&self, w: &mut Writer<'_>) {
        w.obj();
        for (k, x) in [
            ("inputTokens", self.input),
            ("cachedTokens", self.cached),
            ("outputTokens", self.output),
            ("reasoningTokens", self.reasoning),
            ("contextUsed", self.context_used),
        ] {
            if let Some(x) = x {
                w.key(k).int(i64::try_from(x).unwrap_or(i64::MAX));
            }
        }
        w.end_obj();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Cancelled,
    ContextFull,
    Refusal,
    Guardrail,
    Quota,
    RateLimited,
    Network,
    Unavailable,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelError<'a> {
    pub kind: ErrorKind,
    /// When the limit resets, in Unix seconds.
    pub reset: Option<i64>,
    pub message: &'a str,
}

/// Reads the bridge's `kind|reset|message` error text. Plain text is `Other`.
pub fn parse_error(s: &str) -> ModelError<'_> {
    let other = ModelError {
        kind: ErrorKind::Other,
        reset: None,
        message: s,
    };
    let Some((kind, rest)) = s.split_once('|') else {
        return other;
    };
    let Some((reset, message)) = rest.split_once('|') else {
        return other;
    };
    let kind = match kind {
        "cancelled" => ErrorKind::Cancelled,
        "context" => ErrorKind::ContextFull,
        "refusal" => ErrorKind::Refusal,
        "guardrail" => ErrorKind::Guardrail,
        "quota" => ErrorKind::Quota,
        "rate_limited" => ErrorKind::RateLimited,
        "network" => ErrorKind::Network,
        "unavailable" => ErrorKind::Unavailable,
        _ => ErrorKind::Other,
    };
    ModelError {
        kind,
        reset: crate::json::parse_i64(reset.as_bytes()),
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::Buf;
    use std::{
        format,
        string::{String, ToString},
        vec,
        vec::Vec,
    };

    const REPORT: &str = r#"[{"available":true,"contextSize":8192,"id":"on-device","quota":{"status":"unlimited"}},
        {"available":true,"contextSize":32768,"id":"pcc","quota":{"canRequestIncrease":true,"resetEpoch":1796083199,"status":"approaching_limit"}},
        {"id":"future"}]"#;

    fn text(f: impl FnOnce(&mut dyn Sink) -> Result<(), Full>) -> String {
        let mut b = Buf::<512>::new();
        f(&mut b).unwrap();
        b.as_str().to_string()
    }

    #[test]
    fn parses_report() {
        assert_eq!(parse_models(REPORT).count(), 2);
        let p = find(REPORT, ModelId::Pcc).unwrap();
        assert_eq!(p.context_size, Some(32768));
        assert_eq!(p.quota.status, QuotaStatus::ApproachingLimit);
        assert!(p.quota.status.is_warning());
        assert!(text(|s| p.put_description(s)).contains("resets 2026-11-30T23:59:59Z"));
        assert_eq!(
            find(REPORT, ModelId::OnDevice).unwrap().quota.status,
            QuotaStatus::Unlimited
        );
        assert_eq!(parse_models("nope").count(), 0);
        // Our own report format reads back the same.
        let mut b = Buf::<1024>::new();
        let mut w = Writer::new(&mut b);
        w.arr();
        for m in parse_models(REPORT) {
            m.write(&mut w);
        }
        w.end_arr();
        w.finish().unwrap();
        let again: Vec<_> = parse_models(b.as_str())
            .map(|m| (m.id, m.available, m.context_size, m.quota.status))
            .collect();
        let orig: Vec<_> = parse_models(REPORT)
            .map(|m| (m.id, m.available, m.context_size, m.quota.status))
            .collect();
        assert_eq!(again, orig);
    }

    #[test]
    fn picking() {
        assert_eq!(pick(Choice::Auto, REPORT, &[]), Ok(ModelId::Pcc));
        assert_eq!(pick(Choice::Auto, REPORT, &[ModelId::Pcc]), Ok(ModelId::OnDevice));
        let reached = REPORT.replace("approaching_limit", "limit_reached");
        assert_eq!(pick(Choice::Auto, &reached, &[]), Ok(ModelId::OnDevice));
        let e = pick(Choice::Fixed(ModelId::Pcc), &reached, &[]).unwrap_err();
        assert_eq!(e, PickError::OutOfQuota(ModelId::Pcc));
        assert!(text(|s| e.put_description(&reached, s)).contains("limit reached"));
        let none = reached.replace("\"available\":true", "\"available\":false");
        assert_eq!(pick(Choice::Auto, &none, &[]), Err(PickError::NoModel));
        assert_eq!(
            pick(Choice::Fixed(ModelId::OnDevice), "[]", &[]),
            Err(PickError::Unavailable(ModelId::OnDevice))
        );
        for c in Choice::ALL {
            assert_eq!(Choice::parse(c.name()), Some(c));
        }
    }

    #[test]
    fn usage() {
        let u = Usage::parse(r#"{"inputTokens":100,"cachedTokens":40,"outputTokens":20}"#);
        assert_eq!(u.used(), Some(120));
        assert!(text(|s| u.put_description(s)).contains("40 cached"));
        let mut b = Buf::<256>::new();
        let mut w = Writer::new(&mut b);
        u.write(&mut w);
        w.finish().unwrap();
        assert_eq!(Usage::parse(b.as_str()), u);
        assert_eq!(
            text(|s| Usage::default().put_description(s)),
            "not reported by this macOS version"
        );
    }

    #[test]
    fn errors() {
        let e = parse_error("quota|1796083199|Limit reached");
        assert_eq!(e.kind, ErrorKind::Quota);
        assert_eq!(e.reset, Some(1_796_083_199));
        assert_eq!(e.message, "Limit reached");
        assert_eq!(parse_error("context||too long").kind, ErrorKind::ContextFull);
        assert_eq!(parse_error("x|y|a|b").message, "a|b");
        let plain = parse_error("something broke");
        assert_eq!((plain.kind, plain.message), (ErrorKind::Other, "something broke"));
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::sink::Buf;

    fn any_status() -> QuotaStatus {
        match kani::any::<u8>() % 5 {
            0 => QuotaStatus::Unlimited,
            1 => QuotaStatus::BelowLimit,
            2 => QuotaStatus::ApproachingLimit,
            3 => QuotaStatus::LimitReached,
            _ => QuotaStatus::Unknown,
        }
    }

    fn any_model(id: ModelId) -> ModelInfo<'static> {
        ModelInfo {
            id,
            available: kani::any(),
            reason: None,
            context_size: None,
            quota: Quota {
                status: any_status(),
                reset: None,
                can_request_increase: false,
            },
        }
    }

    /// `pick` never selects a model that is unavailable or out of quota.
    #[kani::proof]
    #[kani::unwind(40)]
    fn pick_only_returns_usable_models() {
        let models = [any_model(ModelId::OnDevice), any_model(ModelId::Pcc)];
        let lookup = |id: ModelId| models.iter().copied().find(|m| m.id == id);
        let choice = if kani::any() {
            Choice::Auto
        } else if kani::any() {
            Choice::Fixed(ModelId::Pcc)
        } else {
            Choice::Fixed(ModelId::OnDevice)
        };
        if let Ok(id) = pick_with(choice, lookup, &[]) {
            assert!(lookup(id).is_some_and(|m| m.usable()));
            if let Choice::Fixed(want) = choice {
                assert!(id == want);
            }
        }
    }

    /// Every quota status name survives the JSON writer and reader. The status
    /// has five values; each is checked in turn (the same inputs as one
    /// symbolic choice, and much cheaper for the solver).
    #[kani::proof]
    #[kani::unwind(48)]
    fn status_names_round_trip() {
        for s in [
            QuotaStatus::Unlimited,
            QuotaStatus::BelowLimit,
            QuotaStatus::ApproachingLimit,
            QuotaStatus::LimitReached,
            QuotaStatus::Unknown,
        ] {
            let mut b = Buf::<32>::new();
            assert!(json::put_str(&mut b, s.name()).is_ok());
            let v = json::parse_bytes(b.as_bytes());
            assert!(v.is_ok_and(|v| QuotaStatus::parse(v.as_str()) == s));
        }
    }
}
