//! The access an invitation carries: the projects the person joins and the role they join
//! with. Studio applies it when the person accepts (`Authorization::grant_invited_access_in_tx`).
//! No projects means every project, as a workspace invitation always gave.
use super::tiers::{ADMIN_TIER, CONTRIBUTOR_TIER, READ_ONLY_TIER};
use crate::error::{AppError, AppResult};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// Most projects one invitation names.
const MAX_PROJECTS: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InvitedAccess {
    /// The projects the person joins; empty for every project.
    pub projects: Vec<Uuid>,
    /// The tier they join with; `None` for Contributor, as before.
    pub tier: Option<i16>,
}

impl InvitedAccess {
    /// The access stored on an invitation row: `projects` null for the workspace.
    pub fn stored(projects: Option<Vec<Uuid>>, tier: Option<i16>) -> Self {
        Self {
            projects: projects.unwrap_or_default(),
            tier,
        }
    }

    /// `projects` as the invitation row stores it: null for the workspace.
    pub fn stored_projects(&self) -> Option<&[Uuid]> {
        (!self.projects.is_empty()).then_some(self.projects.as_slice())
    }

    /// Whether the invitation names projects.
    pub fn scoped(&self) -> bool {
        !self.projects.is_empty()
    }

    /// Whether a Studio from before invitations carried access would admit the person with
    /// other access than this: any projects, or a role other than the default Contributor.
    /// Such an invitation is stored so that Studio admits nobody with it.
    pub fn guarded(&self) -> bool {
        self.scoped() || self.tier.is_some()
    }

    /// The role's name, as People and `read members` name tiers.
    pub fn role_name(&self) -> &'static str {
        tier_name(self.tier.unwrap_or(CONTRIBUTOR_TIER))
    }

    /// The validated access for an invitation of organization `org`. `projects` are project
    /// IDs or names in that organization; `role` is a tier's name. An Admin has every
    /// project, so an Admin invitation names none.
    pub async fn resolve(
        conn: &mut PgConnection,
        org: Uuid,
        projects: &[String],
        role: Option<&str>,
    ) -> AppResult<Self> {
        let tier = role.map(parse_tier).transpose()?;
        let wanted: Vec<&str> = projects
            .iter()
            .map(|project| project.trim())
            .filter(|project| !project.is_empty())
            .collect();
        if wanted.is_empty() {
            // A workspace Contributor is what every invitation gave before: stored as the
            // default, so older Studios admit it the same way.
            return Ok(Self {
                projects: Vec::new(),
                tier: tier.filter(|tier| *tier != CONTRIBUTOR_TIER),
            });
        }
        if tier == Some(ADMIN_TIER) {
            return Err(AppError::Invalid(
                "An Admin has access to every project. Invite as Admin without projects, or as Contributor or Read only to these projects.".into(),
            ));
        }
        if wanted.len() > MAX_PROJECTS {
            return Err(AppError::Invalid(format!(
                "An invitation names at most {MAX_PROJECTS} projects."
            )));
        }
        let mut ids = Vec::with_capacity(wanted.len());
        for project in wanted {
            let id = find_project(conn, org, project).await?.ok_or_else(|| {
                AppError::Invalid(format!(
                    "No open project in this instance is called or has the ID \"{project}\". Use a project name or ID from this instance."
                ))
            })?;
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        Ok(Self {
            projects: ids,
            tier,
        })
    }

    /// The access as People and `read members` show a pending invitation:
    /// `{scope: "workspace"|"projects", role, projects: [{projectId, name}]}`.
    pub async fn describe(&self, conn: &mut PgConnection, org: Uuid) -> AppResult<Value> {
        let projects: Vec<Value> = if self.projects.is_empty() {
            Vec::new()
        } else {
            sqlx::query_scalar(
                "SELECT jsonb_build_object('projectId',p.id,'name',p.name) FROM unnest($2::uuid[]) WITH ORDINALITY n(id,ord) JOIN projects p ON p.id=n.id AND p.org_id=$1 ORDER BY n.ord",
            )
            .bind(org)
            .bind(&self.projects)
            .fetch_all(&mut *conn)
            .await?
        };
        Ok(json!({
            "scope": if self.scoped() { "projects" } else { "workspace" },
            "role": self.role_name(),
            "projects": projects,
        }))
    }
}

/// A tier's number from its name. Agents and people write it many ways.
pub fn parse_tier(role: &str) -> AppResult<i16> {
    let normal: String = role
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match normal.as_str() {
        "readonly" | "reader" | "viewer" | "read" => Ok(READ_ONLY_TIER),
        "contributor" | "member" | "write" | "editor" => Ok(CONTRIBUTOR_TIER),
        "admin" | "administrator" => Ok(ADMIN_TIER),
        _ => Err(AppError::Invalid(
            "The role is Admin, Contributor or Read only.".into(),
        )),
    }
}

/// A tier's name from its number.
pub fn tier_name(tier: i16) -> &'static str {
    match tier {
        READ_ONLY_TIER => "Read only",
        ADMIN_TIER => "Admin",
        _ => "Contributor",
    }
}

/// An open project of `org` by ID, or by name ignoring case when exactly one has it.
async fn find_project(
    conn: &mut PgConnection,
    org: Uuid,
    project: &str,
) -> AppResult<Option<Uuid>> {
    if let Ok(id) = Uuid::parse_str(project) {
        return Ok(sqlx::query_scalar(
            "SELECT id FROM projects WHERE org_id=$1 AND id=$2 AND archived_at IS NULL",
        )
        .bind(org)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?);
    }
    let named: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM projects WHERE org_id=$1 AND lower(name)=lower($2) AND archived_at IS NULL LIMIT 2",
    )
    .bind(org)
    .bind(project)
    .fetch_all(&mut *conn)
    .await?;
    match named.as_slice() {
        [one] => Ok(Some(*one)),
        [] => Ok(None),
        _ => Err(AppError::Invalid(format!(
            "More than one project is called \"{project}\". Use its project ID."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_parse_from_the_ways_people_write_them() {
        for (written, tier) in [
            ("Read only", READ_ONLY_TIER),
            ("read_only", READ_ONLY_TIER),
            ("read-only", READ_ONLY_TIER),
            ("Contributor", CONTRIBUTOR_TIER),
            ("ADMIN", ADMIN_TIER),
        ] {
            assert_eq!(parse_tier(written).unwrap(), tier, "{written}");
        }
        assert!(parse_tier("owner").is_err());
    }

    #[test]
    fn workspace_access_stores_no_projects() {
        let workspace = InvitedAccess::stored(None, None);
        assert!(!workspace.scoped());
        assert_eq!(workspace.stored_projects(), None);
        assert_eq!(workspace.role_name(), "Contributor");
        let scoped = InvitedAccess::stored(Some(vec![Uuid::nil()]), Some(READ_ONLY_TIER));
        assert!(scoped.scoped());
        assert_eq!(scoped.role_name(), "Read only");
    }
}
