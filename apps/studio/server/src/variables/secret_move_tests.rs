use super::*;
use std::collections::HashMap;

const KEY: &str = "k1:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

fn kind<'a>(counts: &'a [Counts], kind: &str) -> &'a Counts {
    counts.iter().find(|c| c.kind == kind).expect("kind")
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_the_move_switches_each_google_reference_once_and_can_be_reversed()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("secret_move", |pool| async move {
        let keys = sealed::test_keys(KEY);
        let (org, project) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Org',$2)")
            .bind(org).bind(format!("o-{}", org.simple())).execute(&pool).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'P','p')")
            .bind(project).bind(org).execute(&pool).await?;
        let moved_ref = format!("system-project-{project}-v1");
        let broken_ref = format!("system-project-{project}-v2");
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        for (id, name, reference) in [(a, "A", &moved_ref), (b, "B", &broken_ref)] {
            sqlx::query("INSERT INTO project_variables(id,project_id,name,kind,secret_reference) VALUES($1,$2,$3,'secret',$4)")
                .bind(id).bind(project).bind(name).bind(reference).execute(&pool).await?;
        }
        let google: HashMap<String, String> = [(moved_ref.clone(), "secret-a".to_owned())].into();
        let reader = |owner: Uuid, reference: String| {
            let found = google.get(&reference).cloned();
            async move {
                assert_eq!(owner, project);
                found.ok_or_else(|| AppError::Unavailable("Project credential storage is unavailable.".into()))
            }
        };

        // A check reads and seals every value but changes nothing.
        let check = run_with(&pool, &keys, false, reader).await?;
        assert_eq!((check.verified, check.moved, check.failures.len()), (1, 0, 1));
        assert_eq!(kind(&check.after, "project_secret").google, 2);

        let applied = run_with(&pool, &keys, true, reader).await?;
        assert_eq!((applied.moved, applied.verified), (1, 1));
        assert_eq!(applied.failures.len(), 1);
        assert_eq!(applied.failures[0].row, b.to_string());
        assert!(!serde_json::to_string(&applied)?.contains("secret-a"));
        assert_eq!(kind(&applied.before, "project_secret"), &Counts { kind: "project_secret".into(), google: 2, database: 0, revoked: 0 });
        assert_eq!(kind(&applied.after, "project_secret"), &Counts { kind: "project_secret".into(), google: 1, database: 1, revoked: 0 });
        let switched: String = sqlx::query_scalar("SELECT secret_reference FROM project_variables WHERE id=$1")
            .bind(a).fetch_one(&pool).await?;
        assert_eq!(sealed::read_with(&pool, &keys, project, &switched).await?.as_str(), "secret-a");

        // Running again moves nothing new; the missed row still reads through Google.
        let again = run_with(&pool, &keys, true, reader).await?;
        assert_eq!((again.moved, again.skipped), (0, 0));
        let verified = verify_with(&pool, &keys, reader).await?;
        assert_eq!((verified.verified, verified.failures.len()), (1, 0));

        // The reverse step puts the Google reference back and deletes the moved row.
        let reversed = reverse(&pool).await?;
        assert_eq!(reversed.moved, 1);
        let restored: String = sqlx::query_scalar("SELECT secret_reference FROM project_variables WHERE id=$1")
            .bind(a).fetch_one(&pool).await?;
        assert_eq!(restored, moved_ref);
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app_secrets").fetch_one(&pool).await?, 0);
        Ok(())
    })
    .await
}
