//! What a delivery sandbox costs an hour on a hosted instance: its size's vCPU and memory at
//! the account site's rate without or with Docker (decision "Delivery sandboxes have a size
//! and a Docker setting", phase 3). The account site owns the prices as a price version and
//! serves them, with whether sandbox time is charged yet, at `GET /api/v1/sandbox-prices`
//! (oss-dashboard `pricing::sandbox_rates`). Studio reads them from there, keeps them an
//! hour, and falls back to price version 2 when the account site cannot be reached.
use super::*;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a read of the account site's prices is kept.
const FRESH: Duration = Duration::from_secs(3600);
/// How long the built-in prices stand in after a failed read before Studio asks again.
const RETRY: Duration = Duration::from_secs(300);

/// One kind's prices: per allocated vCPU-hour and GiB-hour, in dollars.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rate {
    pub vcpu_hour: f64,
    pub gib_hour: f64,
}

/// The sandbox prices in force, without and with Docker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rates {
    pub version: i64,
    /// Whether the account site charges sandbox time yet; until then it is only estimated.
    pub charging: bool,
    /// Whether these are the account site's current prices; false for the built-in ones
    /// Studio falls back to, which people see as an estimate without current prices.
    pub current: bool,
    pub without_docker: Rate,
    pub with_docker: Rate,
}

/// Price version 2 (oss-dashboard migration 0056): today's hosted price for both kinds, not
/// charged, and not known to be current.
pub(crate) const BUILT_IN: Rates = Rates {
    version: 2,
    charging: false,
    current: false,
    without_docker: Rate {
        vcpu_hour: 0.05,
        gib_hour: 0.015,
    },
    with_docker: Rate {
        vcpu_hour: 0.05,
        gib_hour: 0.015,
    },
};

/// The vCPU and GiB of a named size. A sandbox recorded before sizes were (no size, or one
/// Studio does not know) ran at Standard.
pub(crate) fn shape(size: Option<&str>) -> (f64, f64) {
    match size {
        Some("small") => (2.0, 4.0),
        Some("large") => (8.0, 16.0),
        Some("extra-large") => (8.0, 32.0),
        _ => (4.0, 8.0),
    }
}

impl Rates {
    /// Dollars an hour for a sandbox of `size`, with Docker or without. A sandbox recorded
    /// before its Docker state was ran without Docker.
    pub(crate) fn hourly(&self, size: Option<&str>, docker: Option<bool>) -> f64 {
        let (vcpus, gib) = shape(size);
        let rate = if docker == Some(true) {
            self.with_docker
        } else {
            self.without_docker
        };
        vcpus * rate.vcpu_hour + gib * rate.gib_hour
    }

    /// Reads the account site's answer; `None` when it is not one.
    fn parse(value: &Value) -> Option<Self> {
        let rate = |kind: &str| {
            let number = |key: &str| value[kind][key].as_str()?.parse::<f64>().ok();
            Some(Rate {
                vcpu_hour: number("vcpuHour").filter(|v| v.is_finite() && *v >= 0.0)?,
                gib_hour: number("gibHour").filter(|v| v.is_finite() && *v >= 0.0)?,
            })
        };
        Some(Self {
            version: value["version"].as_i64()?,
            charging: value["charging"].as_bool()?,
            current: true,
            without_docker: rate("withoutDocker")?,
            with_docker: rate("withDocker")?,
        })
    }
}

static CACHE: Mutex<Option<(Instant, Duration, Rates)>> = Mutex::new(None);

/// The prices in force on this hosted instance: the account site's, kept an hour, else the
/// built-in ones. Call only where `billed` holds; elsewhere nothing is priced.
pub(crate) async fn current(state: &AppState) -> Rates {
    if let Ok(cache) = CACHE.lock()
        && let Some((at, keep, rates)) = *cache
        && at.elapsed() < keep
    {
        return rates;
    }
    let (keep, rates) = match fetch(state).await {
        Ok(rates) => (FRESH, rates),
        Err(error) => {
            tracing::warn!(%error, "Sandbox prices could not be read from the account site; using the built-in prices");
            (RETRY, BUILT_IN)
        }
    };
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some((Instant::now(), keep, rates));
    }
    rates
}

async fn fetch(state: &AppState) -> Result<Rates, String> {
    let origin = spend::dashboard_origin(state).ok_or("no account site origin")?;
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?
        .get(format!(
            "{}/api/v1/sandbox-prices",
            origin.trim_end_matches('/')
        ))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("account site answered {}", response.status()));
    }
    let value: Value = response.json().await.map_err(|e| e.to_string())?;
    Rates::parse(&value).ok_or_else(|| "account site sent no sandbox prices".into())
}

/// Settings > Delivery's price table for the offered `sizes`, or nothing where this
/// installation is not billed.
pub(crate) async fn for_sizes(state: &AppState, sizes: &[String]) -> Option<Value> {
    if !spend::billed(state) {
        return None;
    }
    let sizes: Vec<&str> = sizes.iter().map(String::as_str).collect();
    Some(table(&current(state).await, &sizes))
}

/// The hourly price of each of `sizes` without and with Docker, for Settings > Delivery, and
/// whether sandbox time is charged yet.
pub(crate) fn table(rates: &Rates, sizes: &[&str]) -> Value {
    json!({
        "charging": rates.charging,
        "pricesCurrent": rates.current,
        "version": rates.version,
        "sizes": sizes.iter().map(|size| json!({
            "size": size,
            "withoutDockerUsdHour": rates.hourly(Some(size), Some(false)),
            "withDockerUsdHour": rates.hourly(Some(size), Some(true)),
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_each_size_with_and_without_docker() {
        let rates = Rates {
            with_docker: Rate {
                vcpu_hour: 0.1,
                gib_hour: 0.03,
            },
            ..BUILT_IN
        };
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // Standard: 4 × 0.05 + 8 × 0.015; with Docker 4 × 0.1 + 8 × 0.03.
        assert!(close(rates.hourly(Some("standard"), Some(false)), 0.32));
        assert!(close(rates.hourly(Some("standard"), Some(true)), 0.64));
        assert!(close(rates.hourly(Some("small"), None), 0.16));
        assert!(close(rates.hourly(Some("large"), Some(false)), 0.64));
        assert!(close(rates.hourly(Some("extra-large"), Some(true)), 1.76));
        // Recorded before sizes and Docker state: Standard without Docker.
        assert!(close(rates.hourly(None, None), 0.32));
        let table = table(&rates, &["small", "large"]);
        assert_eq!(table["charging"], false);
        assert_eq!(table["sizes"][1]["size"], "large");
        assert!(close(
            table["sizes"][1]["withDockerUsdHour"].as_f64().unwrap(),
            1.28
        ));
    }

    #[test]
    fn reads_the_account_site_prices_and_refuses_anything_else() {
        let answer = json!({"currency":"usd","version":3,"charging":true,
            "withoutDocker":{"vcpuHour":"0.05","gibHour":"0.015"},
            "withDocker":{"vcpuHour":"0.09","gibHour":"0.027"}});
        let rates = Rates::parse(&answer).unwrap();
        assert_eq!(rates.version, 3);
        assert!(rates.charging);
        assert!(rates.current && !BUILT_IN.current);
        assert_eq!(rates.with_docker.vcpu_hour, 0.09);
        for bad in [
            json!({}),
            json!({"version":3,"charging":true,"withoutDocker":{"vcpuHour":"x","gibHour":"1"},"withDocker":{"vcpuHour":"1","gibHour":"1"}}),
            json!({"version":3,"charging":true,"withoutDocker":{"vcpuHour":"-1","gibHour":"1"},"withDocker":{"vcpuHour":"1","gibHour":"1"}}),
            json!({"version":3,"withoutDocker":{"vcpuHour":"1","gibHour":"1"},"withDocker":{"vcpuHour":"1","gibHour":"1"}}),
        ] {
            assert_eq!(Rates::parse(&bad), None, "{bad}");
        }
    }
}
