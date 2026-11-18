//! How much a model reasons for each job, and the output a call needs for it.
//!
//! A reasoning model counts its reasoning as output. A call therefore asks for enough
//! output to hold the reasoning of its level and then the answer or tool call. Chief's level
//! is the Discovery setting in Settings > Models; a thread's delivery agent uses medium.
use super::catalog::{EFFORTS, Reasoning as Advertised};
use super::*;

/// The level a thread's delivery agent asks for.
const DELIVERY: &str = "medium";
/// The output a call asks for when neither a setting nor the model names a level.
const UNSTATED: &str = "medium";

/// Output tokens one call asks for at each level. Studio grants at most the policy's
/// `max_output_tokens`.
pub(crate) fn output_tokens(effort: &str) -> u64 {
    match effort {
        "none" | "minimal" => 8_192,
        "low" => 12_288,
        "high" => 32_768,
        "xhigh" => 49_152,
        "max" => 64_000,
        _ => 16_384,
    }
}

/// What one model call of a job sends.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Applied {
    /// The level to name in the call; absent leaves the model on its own default.
    pub effort: Option<String>,
    pub max_output_tokens: u64,
}

/// The level `work` wants: Delivery's fixed level, or the saved Discovery setting.
pub(crate) fn wanted(work: &str, saved: Option<String>) -> Option<String> {
    match work {
        "delivery" => Some(DELIVERY.to_owned()),
        "discovery" => saved,
        _ => None,
    }
}

/// A wanted level is sent only when the model advertises it. The output follows the level in
/// effect: the one sent, else the model's own default.
pub(crate) fn applied(wanted: Option<&str>, advertised: &Advertised) -> Applied {
    let effort = wanted
        .filter(|effort| advertised.efforts.iter().any(|offered| offered == effort))
        .map(str::to_owned);
    let in_effect = effort
        .as_deref()
        .or(advertised.default.as_deref())
        .unwrap_or(UNSTATED);
    Applied {
        max_output_tokens: output_tokens(in_effect),
        effort,
    }
}

pub(super) fn valid(effort: &str) -> bool {
    EFFORTS.contains(&effort)
}

/// The Discovery level saved for `actor`: their own when `personal` choices apply to this
/// work, else the instance's.
pub(crate) async fn saved(
    conn: &mut sqlx::PgConnection,
    actor: Uuid,
    personal: bool,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar("SELECT effort FROM provider_model_reasoning WHERE tenant_id=$1 AND role='discovery' AND ((scope='personal' AND owner_user_id=$2 AND $3) OR scope='instance') ORDER BY scope='personal' DESC LIMIT 1")
        .bind(tenant()?).bind(actor).bind(personal).fetch_optional(conn).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(efforts: &[&str], default: Option<&str>) -> Advertised {
        Advertised {
            efforts: efforts.iter().map(|effort| (*effort).to_owned()).collect(),
            default: default.map(str::to_owned),
        }
    }

    #[test]
    fn a_level_is_sent_only_to_a_model_that_advertises_it() {
        let particle = model(&EFFORTS, Some("high"));
        assert_eq!(
            applied(Some("low"), &particle),
            Applied {
                effort: Some("low".into()),
                max_output_tokens: 12_288
            }
        );
        let argon = model(&["low", "medium", "high"], Some("medium"));
        assert_eq!(
            applied(Some("max"), &argon),
            Applied {
                effort: None,
                max_output_tokens: 16_384
            }
        );
        assert_eq!(
            applied(Some("medium"), &Advertised::default()),
            Applied {
                effort: None,
                max_output_tokens: 16_384
            }
        );
    }

    #[test]
    fn output_follows_the_level_in_effect() {
        let particle = model(&EFFORTS, Some("high"));
        // No setting: the model reasons at its own default, so the call needs that much room.
        assert_eq!(applied(None, &particle).max_output_tokens, 32_768);
        let tokens: Vec<u64> = EFFORTS.iter().map(|effort| output_tokens(effort)).collect();
        assert!(tokens.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(tokens.last(), Some(&64_000));
    }

    #[test]
    fn delivery_asks_for_medium_and_discovery_for_its_setting() {
        assert_eq!(
            wanted("delivery", Some("max".into())).as_deref(),
            Some("medium")
        );
        assert_eq!(
            wanted("discovery", Some("low".into())).as_deref(),
            Some("low")
        );
        assert_eq!(wanted("discovery", None), None);
        assert_eq!(wanted("system", Some("low".into())), None);
    }
}
