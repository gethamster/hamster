//! Thread titles cut at 85 characters by the old `idea.take(85)` rule end at a word instead.

use sqlx::PgPool;

use super::idea_title;
use crate::error::AppResult;

const BATCH: i64 = 200;

/// Rewrites each stored title that is exactly the old cut (the first 85 characters of the trimmed
/// idea, which is longer) by `idea_title`'s rule, and returns how many it changed. A title a
/// person edited or Chief wrote differs from the cut and stays. The update also names the old
/// title, so a title changed meanwhile stays. A rewritten title no longer equals the cut, so a
/// second pass changes nothing.
pub async fn end_cut_titles_at_a_word_pass(pool: &PgPool) -> AppResult<u64> {
    let mut changed = 0;
    loop {
        let rows: Vec<(uuid::Uuid, String, String)> = sqlx::query_as(
            "SELECT id,title,brief FROM workspace_threads WHERE char_length(btrim(brief))>85 AND title=left(btrim(brief),85) LIMIT $1",
        )
        .bind(BATCH)
        .fetch_all(pool)
        .await?;
        let mut batch = 0;
        for (id, old, brief) in &rows {
            let new = idea_title(brief);
            if new == *old {
                continue;
            }
            batch += sqlx::query("UPDATE workspace_threads SET title=$2 WHERE id=$1 AND title=$3")
                .bind(id)
                .bind(&new)
                .bind(old)
                .execute(pool)
                .await?
                .rows_affected();
        }
        changed += batch;
        // Rows idea_title leaves as they are would come back every loop; stop when none changed.
        if batch == 0 {
            return Ok(changed);
        }
    }
}

/// Runs the pass once after Studio starts, then stops; a failed pass warns and does not run again
/// until the next start, which finds the same rows.
pub async fn end_cut_titles_at_a_word(pool: PgPool) {
    match end_cut_titles_at_a_word_pass(&pool).await {
        Ok(0) => {}
        Ok(changed) => tracing::info!(
            changed,
            "Ended thread titles cut at 85 characters at a word"
        ),
        Err(error) => tracing::warn!(%error, "Ending cut thread titles at a word pending"),
    }
}

#[cfg(test)]
mod tests {
    use super::end_cut_titles_at_a_word_pass;

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; Pg only"]
    async fn postgres_old_cut_titles_end_at_a_word_and_edited_titles_stay() -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("cut_titles", 4).await?;
        let pool = scratch.pool();
        let result = async {
            let long = "Redesign the version-history picker, and make the release record show who approved it and when it was published";
            let cut: String = long.chars().take(85).collect();
            let org = uuid::Uuid::new_v4();
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Acme','acme')").bind(org).execute(&pool).await?;
            let user = uuid::Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Ada','ada@example.com')").bind(user).execute(&pool).await?;
            let unbroken = "x".repeat(200);
            let unbroken_cut = "x".repeat(85);
            let mut ids = Vec::new();
            for (title, brief) in [
                (cut.as_str(), long),
                ("Renamed by a person", long),
                ("Short idea", "Short idea"),
                (unbroken_cut.as_str(), unbroken.as_str()),
            ] {
                let id = uuid::Uuid::new_v4();
                sqlx::query("INSERT INTO resources(id,org_id,kind,private,creator_id) VALUES($1,$2,'thread',false,$3)")
                    .bind(id).bind(org).bind(user).execute(&pool).await?;
                sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$3)")
                    .bind(id).bind(title).bind(brief).execute(&pool).await?;
                ids.push(id);
            }
            let titles = || async {
                sqlx::query_scalar::<_, String>("SELECT title FROM workspace_threads WHERE id=ANY($1) ORDER BY array_position($1,id)")
                    .bind(&ids).fetch_all(&pool).await
            };
            assert_eq!(end_cut_titles_at_a_word_pass(&pool).await?, 2);
            let after = titles().await?;
            assert_eq!(after[0], "Redesign the version-history picker, and make the release record show who approved…");
            assert_eq!(after[1], "Renamed by a person");
            assert_eq!(after[2], "Short idea");
            assert_eq!(after[3], format!("{unbroken_cut}…"));
            assert_eq!(end_cut_titles_at_a_word_pass(&pool).await?, 0);
            assert_eq!(titles().await?, after);
            anyhow::Ok(())
        }
        .await;
        scratch.drop().await?;
        result
    }
}
