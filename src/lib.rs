//! Minors under the US state privacy laws for Laravel for Rust: keep the age from age checks that
//! expire (never the document or birth date), no targeted advertising or sale of a known minor's
//! data (under the state's minor age, 13 to 18) without consent (from the minor at 13 or over,
//! from a verified parent or guardian under 13, COPPA), never under 18 in Maryland, optionally
//! treat users with no age result as under 13, and guard routes with [`EnsureVerifiedAdult`].

use std::marker::PhantomData;

use laravel::auth::Authenticatable;
use laravel::config::{Config, Env};
use laravel::console::clap;
use laravel::container::Registrar;
use laravel::db::{self, col};
use laravel::foundation::ServiceProvider;
use laravel::http::{IntoResponse, Middleware, Next, Redirect, Request, Response};
use laravel::model::{create, model, update};
use laravel::time::{Span, Timestamp, ToSpan, tz::TimeZone};
use laravel_rust_privacy::Subject;
use laravel_rust_us_privacy::{MinorRule, StateRules};
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssuranceMethod {
    /// Never a reliable age check.
    SelfDeclaration,
    /// Age signal from the operating system.
    OsSignal,
    /// Age signal from the app store.
    StoreSignal,
    Document,
    FacialEstimation,
    VerifiableCredential,
    /// Age stated by a linked, verified guardian.
    Guardian,
}

impl AssuranceMethod {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SelfDeclaration => "self_declaration",
            Self::OsSignal => "os_signal",
            Self::StoreSignal => "store_signal",
            Self::Document => "document",
            Self::FacialEstimation => "facial_estimation",
            Self::VerifiableCredential => "verifiable_credential",
            Self::Guardian => "guardian",
        }
    }
}

/// Package config. Change it with `config.section_mut::<MinorsConfig>()` in the app.
#[derive(Debug, Clone)]
pub struct MinorsConfig {
    /// Below this age, the consent must come from a parent or guardian (COPPA). Default 13. The
    /// age below which consent is needed at all comes from each state's law (`minor_age`).
    pub parent_age: i64,
    /// Methods that count as reliable age checks. Never self-declaration.
    pub reliable_methods: Vec<AssuranceMethod>,
    /// How long a result stays valid, per method (`None` = forever).
    pub valid_for: Vec<(AssuranceMethod, Option<Span>)>,
    /// `US_PRIVACY_MINORS_TREAT_UNKNOWN_AS_MINOR`, default false: most laws apply when you know
    /// the age, or wilfully disregard it. Turn it on to treat users with no age result as under
    /// 13, e.g. for a service directed to children.
    pub treat_unknown_as_minor: bool,
    /// `US_PRIVACY_MINORS_VERIFY_URL`: where [`EnsureVerifiedAdult`] sends users; unset = 403.
    pub verify_url: Option<String>,
}

impl Default for MinorsConfig {
    fn default() -> Self {
        use AssuranceMethod as M;
        Self {
            parent_age: 13,
            reliable_methods: vec![
                M::OsSignal,
                M::StoreSignal,
                M::Document,
                M::FacialEstimation,
                M::VerifiableCredential,
            ],
            valid_for: vec![
                (M::SelfDeclaration, Some(1.year())),
                (M::OsSignal, Some(30.days())),
                (M::StoreSignal, Some(30.days())),
                (M::Document, Some(1.year())),
                (M::FacialEstimation, Some(1.year())),
                (M::VerifiableCredential, Some(1.year())),
                (M::Guardian, Some(1.year())),
            ],
            treat_unknown_as_minor: false,
            verify_url: None,
        }
    }
}

fn config() -> MinorsConfig {
    laravel::config::config().section::<MinorsConfig>().clone()
}

/// One age check: the age at `assured_at`, never what was used to reach it (data minimization).
#[model(table = "us_privacy_age_assurances")]
pub struct AgeAssurance {
    pub id: i64,
    pub subject_type: String,
    pub subject_id: String,
    pub age: i64,
    pub method: String,
    pub provider: Option<String>,
    pub assured_at: Timestamp,
    pub expires_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl AgeAssurance {
    /// The checked age plus the whole years since the check (a lower bound).
    #[must_use]
    pub fn current_age(&self) -> i64 {
        let (then, now) = (
            self.assured_at.to_zoned_datetime(TimeZone::UTC).date(),
            Timestamp::now().to_zoned_datetime(TimeZone::UTC).date(),
        );
        let mut years = i64::from(now.year() - then.year());
        if (now.month(), now.day()) < (then.month(), then.day()) {
            years -= 1;
        }
        self.age + years.max(0)
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.expires_at.is_none_or(|at| at > Timestamp::now())
    }
}

/// Links a minor's account to a parent or guardian, who consents for consumers under 13 (COPPA).
#[model(table = "us_privacy_guardian_links")]
pub struct GuardianLink {
    pub id: i64,
    pub minor_type: String,
    pub minor_id: String,
    pub guardian_type: String,
    pub guardian_id: String,
    pub relationship: Option<String>,
    pub verified_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl GuardianLink {
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.verified_at.is_some() && self.revoked_at.is_none()
    }

    /// Verified with reasonable efforts.
    ///
    /// # Errors
    ///
    /// When the update fails.
    pub async fn verify(&mut self) -> laravel::Result<()> {
        update!(self {
            verified_at: Some(Timestamp::now())
        })
        .await
    }

    /// # Errors
    ///
    /// When the update fails.
    pub async fn revoke(&mut self) -> laravel::Result<()> {
        update!(self {
            revoked_at: Some(Timestamp::now())
        })
        .await
    }
}

/// Record the result of an age check. Pass the age, never the document.
///
/// # Errors
///
/// For an age outside 0..=130, or when the insert fails.
pub async fn assure(
    subject: &Subject,
    age: u32,
    method: AssuranceMethod,
    provider: Option<&str>,
) -> laravel::Result<AgeAssurance> {
    if age > 130 {
        return Err(laravel::Error::msg(format!("Invalid age [{age}].")));
    }
    let valid_for = config()
        .valid_for
        .iter()
        .find(|(m, _)| *m == method)
        .and_then(|(_, span)| *span);
    let expires_at = match valid_for {
        Some(span) => Some(
            Timestamp::now()
                .to_zoned_datetime(TimeZone::UTC)
                .checked_add(span)?
                .timestamp(),
        ),
        None => None,
    };
    create!(AgeAssurance {
        subject_type: subject.kind.clone(),
        subject_id: subject.id.clone(),
        age: i64::from(age),
        method: method.as_str(),
        provider: provider.map(str::to_owned),
        assured_at: Timestamp::now(),
        expires_at,
    })
    .await
}

/// The subject's age and whether a reliable method backs it. Reliable results outweigh
/// self-declaration; among the counted results, the youngest wins (the most protective reading).
async fn decide(subject: Option<&Subject>) -> laravel::Result<(Option<i64>, bool)> {
    let Some(subject) = subject else {
        return Ok((None, false));
    };
    let valid: Vec<AgeAssurance> = AgeAssurance::query()
        .filter(
            AgeAssurance::subject_type.eq(subject.kind.as_str())
                & AgeAssurance::subject_id.eq(subject.id.as_str()),
        )
        .get()
        .await?
        .into_iter()
        .filter(AgeAssurance::is_valid)
        .collect();
    let reliable_methods: Vec<&str> = config()
        .reliable_methods
        .iter()
        .map(|m| m.as_str())
        .collect();
    let reliable: Vec<&AgeAssurance> = valid
        .iter()
        .filter(|a| reliable_methods.contains(&a.method.as_str()))
        .collect();
    let counted: Vec<&AgeAssurance> = if reliable.is_empty() {
        valid.iter().collect()
    } else {
        reliable.clone()
    };
    let age = counted.iter().map(|a| a.current_age()).min();
    Ok((age, !reliable.is_empty()))
}

/// The current age, `None` when unknown.
///
/// # Errors
///
/// When the query fails.
pub async fn age(subject: Option<&Subject>) -> laravel::Result<Option<i64>> {
    Ok(decide(subject).await?.0)
}

/// A reliable method says 18 or more.
///
/// # Errors
///
/// When the query fails.
pub async fn is_verified_adult(subject: Option<&Subject>) -> laravel::Result<bool> {
    let (age, reliable) = decide(subject).await?;
    Ok(reliable && age.is_some_and(|age| age >= 18))
}

fn below(subject_age: Option<i64>, limit: i64) -> bool {
    subject_age.map_or(config().treat_unknown_as_minor, |age| age < limit)
}

/// Known to be under the minor age of `rules` (13, 16, 17 or 18), or unknown when
/// `treat_unknown_as_minor` is on. Without a state law (`None`) only the COPPA age of 13 counts.
///
/// # Errors
///
/// When the query fails.
pub async fn is_minor_under(
    subject: Option<&Subject>,
    rules: Option<&StateRules>,
) -> laravel::Result<bool> {
    let parent_age = config().parent_age;
    let minor_age = rules.map_or(parent_age, |rules| i64::from(rules.minor_age));
    Ok(below(age(subject).await?, minor_age.max(parent_age)))
}

/// Under 13: only a parent or guardian can consent (COPPA, and every state law).
///
/// # Errors
///
/// When the query fails.
pub async fn needs_parent(subject: Option<&Subject>) -> laravel::Result<bool> {
    Ok(below(age(subject).await?, config().parent_age))
}

fn active_links(minor: &Subject) -> db::Condition {
    GuardianLink::minor_type.eq(minor.kind.as_str())
        & GuardianLink::minor_id.eq(minor.id.as_str())
        & col("verified_at").is_not_null()
        & col("revoked_at").is_null()
}

/// # Errors
///
/// When the query fails.
pub async fn has_guardian(minor: &Subject) -> laravel::Result<bool> {
    GuardianLink::query()
        .filter(active_links(minor))
        .exists()
        .await
}

/// Link a minor to their parent or guardian. Only a `verified` link counts (or call
/// [`GuardianLink::verify`] once checked).
///
/// # Errors
///
/// When the insert fails.
pub async fn link(
    minor: &Subject,
    guardian: &Subject,
    relationship: Option<&str>,
    verified: bool,
) -> laravel::Result<GuardianLink> {
    create!(GuardianLink {
        minor_type: minor.kind.clone(),
        minor_id: minor.id.clone(),
        guardian_type: guardian.kind.clone(),
        guardian_id: guardian.id.clone(),
        relationship: relationship.map(str::to_owned),
        verified_at: verified.then(Timestamp::now),
        revoked_at: None::<Timestamp>,
    })
    .await
}

/// The minor's active guardians.
///
/// # Errors
///
/// When the query fails.
pub async fn guardians(minor: &Subject) -> laravel::Result<Vec<Subject>> {
    Ok(GuardianLink::query()
        .filter(active_links(minor))
        .get()
        .await?
        .into_iter()
        .map(|link| Subject::new(link.guardian_type, link.guardian_id))
        .collect())
}

/// Consent to targeted advertising and sale of the personal data of a known minor (under the
/// state's minor age): from the minor at 13 or over, from a parent or guardian under 13.
#[model(table = "us_privacy_minor_opt_ins")]
pub struct OptIn {
    pub id: i64,
    pub subject_type: String,
    pub subject_id: String,
    /// `None` when the minor consented; the guardian link when a parent did.
    pub guardian_link_id: Option<i64>,
    pub opted_in_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl OptIn {
    #[must_use]
    pub fn by_parent(&self) -> bool {
        self.guardian_link_id.is_some()
    }
}

/// Consent to targeted advertising and sale for a known minor. From 13 the minor consents;
/// under 13 pass the verified guardian link of the parent who authorizes it.
///
/// # Errors
///
/// Under 13 without an active guardian link of this minor, or when a query fails.
pub async fn opt_in(subject: &Subject, by_parent: Option<&GuardianLink>) -> laravel::Result<OptIn> {
    if needs_parent(Some(subject)).await?
        && !by_parent.is_some_and(|link| {
            link.is_active() && link.minor_type == subject.kind && link.minor_id == subject.id
        })
    {
        return Err(laravel::Error::msg(
            "Consumers under 13 need the consent of a verified parent or guardian (COPPA).",
        ));
    }
    create!(OptIn {
        subject_type: subject.kind.clone(),
        subject_id: subject.id.clone(),
        guardian_link_id: by_parent.map(|link| link.id),
        opted_in_at: Timestamp::now(),
        revoked_at: None::<Timestamp>,
    })
    .await
}

async fn active_opt_ins(subject: &Subject) -> laravel::Result<Vec<OptIn>> {
    OptIn::query()
        .filter(
            OptIn::subject_type.eq(subject.kind.as_str())
                & OptIn::subject_id.eq(subject.id.as_str())
                & col("revoked_at").is_null(),
        )
        .order_by(OptIn::id.asc())
        .get()
        .await
}

/// The minor, or the parent, withdraws the consent.
///
/// # Errors
///
/// When a query fails.
pub async fn revoke_opt_in(subject: &Subject) -> laravel::Result<()> {
    for mut opt_in in active_opt_ins(subject).await? {
        let opt_in = &mut opt_in;
        update!(opt_in {
            revoked_at: Some(Timestamp::now())
        })
        .await?;
    }
    Ok(())
}

/// A valid consent. A consumer's own consent no longer counts if they turn out to be under 13.
///
/// # Errors
///
/// When a query fails.
pub async fn has_opted_in(subject: &Subject) -> laravel::Result<bool> {
    let Some(latest) = active_opt_ins(subject).await?.pop() else {
        return Ok(false);
    };
    Ok(latest.by_parent() || !needs_parent(Some(subject)).await?)
}

/// Whether you may use this consumer's data for targeted advertising or sell it, as far as their
/// age goes under `rules` (their state's law): at or over the state's minor age, or under it with
/// consent; never under 18 in Maryland. Combine with laravel-rust-us-privacy-opt-out.
///
/// # Errors
///
/// When a query fails.
pub async fn allows(
    subject: Option<&Subject>,
    rules: Option<&StateRules>,
) -> laravel::Result<bool> {
    let Some(subject) = subject else {
        return Ok(!config().treat_unknown_as_minor);
    };
    if !is_minor_under(Some(subject), rules).await? {
        return Ok(true);
    }
    Ok(
        rules.is_none_or(|rules| rules.minor_rule != MinorRule::Prohibited)
            && has_opted_in(subject).await?,
    )
}

/// Subjects known to be minors under `rules` without a valid consent: no targeted advertising or
/// sale.
///
/// # Errors
///
/// When a query fails.
pub async fn without_opt_in(rules: Option<&StateRules>) -> laravel::Result<Vec<Subject>> {
    // ponytail: loads every result; paginate by subject if the table grows large.
    let mut subjects: Vec<Subject> = Vec::new();
    for assurance in AgeAssurance::query()
        .order_by(AgeAssurance::id.asc())
        .get()
        .await?
    {
        let valid = assurance.is_valid();
        let subject = Subject::new(assurance.subject_type, assurance.subject_id);
        if valid && !subjects.contains(&subject) {
            subjects.push(subject);
        }
    }
    let mut missing = Vec::new();
    for subject in subjects {
        if is_minor_under(Some(&subject), rules).await? && !has_opted_in(&subject).await? {
            missing.push(subject);
        }
    }
    Ok(missing)
}

/// Lets only reliably verified adults through: the others go to `US_PRIVACY_MINORS_VERIFY_URL`, or
/// get a 403.
pub struct EnsureVerifiedAdult<U>(PhantomData<fn() -> U>);

impl<U> EnsureVerifiedAdult<U> {
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<U> Default for EnsureVerifiedAdult<U> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U> Clone for EnsureVerifiedAdult<U> {
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl<U: Authenticatable> Middleware for EnsureVerifiedAdult<U> {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let subject = request.user::<U>().await?.as_ref().map(Subject::of);
        if is_verified_adult(subject.as_ref()).await? {
            return Ok(next.run(request).await);
        }
        let wants_json = request
            .header("accept")
            .is_some_and(|accept| accept.contains("json"));
        match config().verify_url {
            Some(url) if !wants_json => Ok(Redirect::to(url).into_response()),
            _ => Err(laravel::abort_with(403, "Age verification required.")),
        }
    }
}

/// `us-privacy:minors [--state=XX] [--json]`: users known to be minors without consent.
#[derive(clap::Parser)]
#[command(
    name = "us-privacy:minors",
    about = "List users known to be minors without consent: no targeted advertising or sale of their data"
)]
pub struct MinorsCommand {
    /// Two-letter state code (default: the strictest rules, minors under 18).
    #[arg(long)]
    state: Option<String>,
    #[arg(long)]
    json: bool,
}

#[laravel::console::command]
impl MinorsCommand {
    async fn handle(self) -> laravel::Result<()> {
        let rules =
            laravel_rust_us_privacy::rules_for(self.state.as_deref(), laravel::time::today());
        let prohibited = rules
            .as_ref()
            .is_some_and(|rules| rules.minor_rule == MinorRule::Prohibited);
        let mut rows = Vec::new();
        for subject in without_opt_in(rules.as_ref()).await? {
            let age = age(Some(&subject)).await?;
            let by = if prohibited {
                "none (prohibited)"
            } else if needs_parent(Some(&subject)).await? {
                "parent"
            } else {
                "minor"
            };
            rows.push(
                json!({ "type": subject.kind, "id": subject.id, "age": age, "consent_by": by }),
            );
        }
        if self.json {
            println!("{:#}", json!(rows));
        } else {
            println!(
                "{} minor(s) without consent under {}.",
                rows.len(),
                rules
                    .as_ref()
                    .map_or("no state law", |rules| rules.name.as_str())
            );
            for row in &rows {
                println!(
                    "  {}#{} age {} consent by {}",
                    row["type"], row["id"], row["age"], row["consent_by"]
                );
            }
        }
        Ok(())
    }
}

/// Registers the migrations and `us-privacy:minors`. Register `UsPrivacyServiceProvider` too.
pub struct UsPrivacyMinorsServiceProvider;

impl ServiceProvider for UsPrivacyMinorsServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(MinorsConfig {
            treat_unknown_as_minor: env
                .get("US_PRIVACY_MINORS_TREAT_UNKNOWN_AS_MINOR")
                .unwrap_or(false),
            verify_url: env
                .get::<String>("US_PRIVACY_MINORS_VERIFY_URL")
                .filter(|url| !url.is_empty()),
            ..MinorsConfig::default()
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.migrations().add(migrations());
        app.commands().add::<MinorsCommand>();
    }
}

laravel::db::migrations!(fn migrations = "database/migrations");
