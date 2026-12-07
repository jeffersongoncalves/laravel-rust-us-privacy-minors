use laravel::config::Env;
use laravel::testing::prelude::*;
use laravel_rust_privacy::Subject;
use laravel_rust_us_privacy::{UsPrivacyServiceProvider, state};
use laravel_rust_us_privacy_minors::{
    AssuranceMethod, UsPrivacyMinorsServiceProvider, age, allows, assure, guardians, has_opted_in,
    is_minor_under, is_verified_adult, link, needs_parent, opt_in, revoke_opt_in, without_opt_in,
};

fn app(treat_unknown: &'static str) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            ),
            ("DB_CONNECTION", "primary"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("US_PRIVACY_MINORS_TREAT_UNKNOWN_AS_MINOR", treat_unknown),
        ]))
        .with_providers(|providers| {
            providers.add(UsPrivacyServiceProvider::new());
            providers.add(UsPrivacyMinorsServiceProvider);
        })
        .refresh_database()
        .create()
}

#[tokio::test]
async fn consent_by_age_and_parent() {
    app("false")
        .scope(async || {
            let colorado = state("CO");
            let co = colorado.as_ref();
            let ana = Subject::new("User", 1);
            let dad = Subject::new("User", 2);
            let teen = Subject::new("User", 3);
            let bob = Subject::new("User", 4);

            assert_eq!(age(Some(&ana)).await?, None);
            assert!(!needs_parent(Some(&ana)).await?, "actual knowledge only");
            assert!(allows(Some(&ana), co).await?);
            assert!(allows(None, co).await?);
            assert!(
                assure(&ana, 131, AssuranceMethod::Document, None)
                    .await
                    .is_err()
            );

            assure(&ana, 30, AssuranceMethod::SelfDeclaration, None).await?;
            assure(&ana, 12, AssuranceMethod::Document, Some("idnow")).await?;
            assert_eq!(age(Some(&ana)).await?, Some(12), "reliable result wins");
            assert!(needs_parent(Some(&ana)).await?);
            assert!(!allows(Some(&ana), co).await?);
            assert!(opt_in(&ana, None).await.is_err(), "under 13 needs a parent");

            let pending = link(&ana, &dad, Some("father"), false).await?;
            assert!(
                opt_in(&ana, Some(&pending)).await.is_err(),
                "unverified link"
            );
            let other = link(&teen, &dad, None, true).await?;
            assert!(
                opt_in(&ana, Some(&other)).await.is_err(),
                "another minor's link"
            );
            let mut verified = pending;
            verified.verify().await?;
            assert_eq!(guardians(&ana).await?, std::slice::from_ref(&dad));
            opt_in(&ana, Some(&verified)).await?;
            assert!(allows(Some(&ana), co).await?);

            assure(&teen, 16, AssuranceMethod::OsSignal, None).await?;
            assert!(is_minor_under(Some(&teen), co).await?, "Colorado: under 18");
            assert!(!is_minor_under(Some(&teen), state("VA").as_ref()).await?);
            assert!(!is_minor_under(Some(&teen), state("OR").as_ref()).await?);
            assert!(!is_minor_under(Some(&teen), None).await?, "COPPA only");
            assert!(!needs_parent(Some(&teen)).await?);
            assert_eq!(without_opt_in(co).await?, std::slice::from_ref(&teen));
            assert!(without_opt_in(None).await?.is_empty());
            opt_in(&teen, None).await?;
            assert!(has_opted_in(&teen).await?);
            assert!(allows(Some(&teen), co).await?);
            assert!(
                !allows(Some(&teen), state("MD").as_ref()).await?,
                "Maryland bans it under 18, consent or not"
            );
            assert!(without_opt_in(co).await?.is_empty());
            revoke_opt_in(&teen).await?;
            assert!(!allows(Some(&teen), co).await?);
            assert!(allows(Some(&teen), state("VA").as_ref()).await?);

            assure(&bob, 12, AssuranceMethod::SelfDeclaration, None).await?;
            assert!(needs_parent(Some(&bob)).await?);

            assure(&bob, 40, AssuranceMethod::VerifiableCredential, None).await?;
            assert!(is_verified_adult(Some(&bob)).await?);
            assert!(allows(Some(&bob), state("MD").as_ref()).await?);
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn unknown_age_counts_as_under_13_when_configured() {
    app("true")
        .scope(async || {
            let ana = Subject::new("User", 1);
            assert!(needs_parent(Some(&ana)).await?);
            assert!(!allows(Some(&ana), None).await?);
            assert!(!allows(None, None).await?);
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn own_consent_stops_counting_under_13() {
    app("false")
        .scope(async || {
            let teen = Subject::new("User", 1);
            assure(&teen, 14, AssuranceMethod::SelfDeclaration, None).await?;
            opt_in(&teen, None).await?;
            assert!(has_opted_in(&teen).await?);
            assure(&teen, 12, AssuranceMethod::Document, None).await?;
            assert!(!has_opted_in(&teen).await?, "now known to be under 13");
            Ok::<(), laravel::Error>(())
        })
        .await
        .unwrap();
}
