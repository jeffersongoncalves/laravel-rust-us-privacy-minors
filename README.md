![Laravel Rust US Privacy Minors](banners/laravel-rust-us-privacy-minors.png)

# Laravel Rust US Privacy Minors

[![Release](https://img.shields.io/github/v/release/jeffersongoncalves/laravel-rust-us-privacy-minors?style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-us-privacy-minors/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/jeffersongoncalves/laravel-rust-us-privacy-minors/tests.yml?branch=main&label=tests&style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-us-privacy-minors/actions/workflows/tests.yml)
[![License](https://img.shields.io/github/license/jeffersongoncalves/laravel-rust-us-privacy-minors?style=flat-square)](LICENSE.md)

Minors under the US state privacy laws for [Laravel for Rust](https://laravel.com/rust): keep the age from age checks that expire (never the document, selfie or birth date), no targeted advertising or sale of a known minor's data without consent, under each state's minor age (13 in Virginia, 16 in Oregon, 17 in New Jersey, 18 in Colorado or Connecticut...), consent from a verified parent or guardian under 13 (COPPA), never under 18 in Maryland, optionally treat users with no age result as under 13, and guard routes with the `EnsureVerifiedAdult` middleware.

Rust port of [jeffersongoncalves/laravel-us-privacy-minors](https://github.com/jeffersongoncalves/laravel-us-privacy-minors). The state rules come from [laravel-rust-us-privacy](https://github.com/jeffersongoncalves/laravel-rust-us-privacy).

> Laravel for Rust is in beta (0.x). This crate follows it and may break with it until 1.0.
>
> This crate gives you tooling. It does not make you compliant on its own.

## Installation

```toml
[dependencies]
laravel-rust-privacy = { git = "https://github.com/jeffersongoncalves/laravel-rust-privacy" }
laravel-rust-us-privacy = { git = "https://github.com/jeffersongoncalves/laravel-rust-us-privacy" }
laravel-rust-us-privacy-minors = { git = "https://github.com/jeffersongoncalves/laravel-rust-us-privacy-minors" }
```

```rust
providers.add(laravel_rust_us_privacy::UsPrivacyServiceProvider::new());
providers.add(laravel_rust_us_privacy_minors::UsPrivacyMinorsServiceProvider); // migrations + us-privacy:minors
```

| Env | Default | |
|---|---|---|
| `US_PRIVACY_MINORS_TREAT_UNKNOWN_AS_MINOR` | `false` | Most laws apply when you know the age, or wilfully disregard it. Turn it on to treat users with no age result as under 13, e.g. for a service directed to children |
| `US_PRIVACY_MINORS_VERIFY_URL` | | Where `EnsureVerifiedAdult` sends users without a reliable adult result; unset = 403 |

The parent age (13), the reliable methods and how long each result stays valid live in `MinorsConfig` (`config.section_mut::<MinorsConfig>()`). Self-declaration is never reliable; OS and store signals last 30 days, the rest a year.

## Usage

Pass the consumer's state rules (`laravel_rust_us_privacy::state("CO")`, `rules_for`, `rules_for_request`). With `None` (no state law) only the COPPA age of 13 counts.

```rust
use laravel_rust_privacy::Subject;
use laravel_rust_us_privacy::state;
use laravel_rust_us_privacy_minors::{self as minors, AssuranceMethod};

let colorado = state("CO");
let co = colorado.as_ref();
let ana = Subject::new("User", 1);
let bob = Subject::new("User", 2);

minors::assure(&ana, 12, AssuranceMethod::Document, Some("idnow")).await?; // the age only
minors::age(Some(&ana)).await?;                     // Some(12): reliable results win, youngest counts
minors::needs_parent(Some(&ana)).await?;            // true: under 13
minors::is_minor_under(Some(&ana), co).await?;      // true: Colorado counts minors under 18
minors::allows(Some(&ana), co).await?;              // false until someone consents

let dad = minors::link(&ana, &bob, Some("father"), true).await?; // verified link
minors::opt_in(&ana, Some(&dad)).await?;            // a parent's consent under 13
minors::allows(Some(&ana), co).await?;              // true
minors::allows(Some(&ana), state("MD").as_ref()).await?; // false: Maryland bans it under 18
minors::revoke_opt_in(&ana).await?;

minors::opt_in(&teen, None).await?;                 // 13 or over: the minor consents
minors::without_opt_in(co).await?;                  // known minors without consent
minors::is_verified_adult(Some(&bob)).await?;
```

A consumer's own consent stops counting once they turn out to be under 13. Combine `allows` with [laravel-rust-us-privacy-opt-out](https://github.com/jeffersongoncalves/laravel-rust-us-privacy-opt-out).

```rust
route.get("/adults", handler).middleware(EnsureVerifiedAdult::<User>::new());
```

```bash
your-app us-privacy:minors              # the strictest rules (minors under 18)
your-app us-privacy:minors --state=VA   # Virginia's law
your-app us-privacy:minors --json
```

## Errors

Every async function returns `laravel::Result`: an age above 130 and a consent under 13 without an active guardian link of that minor are errors. Differences from the PHP package: subjects are `Subject { kind, id }` instead of Eloquent models, and the state rules are passed as `Option<&StateRules>`.

## Testing

```bash
cargo test
```

On Windows, run the database tests in Docker (`rust:1`); SQLite paths on `D:\` trip the test database.

## License

The MIT License (MIT). See [LICENSE](LICENSE.md).
