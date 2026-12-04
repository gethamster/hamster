use super::*;

const KEY_A: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const KEY_B: &str = "ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8=";

#[test]
fn the_setting_lists_keys_current_first_and_names_problems_without_bytes() {
    let keys = Keys::parse(&format!("k2:{KEY_B}, k1:{KEY_A}")).expect("keys");
    assert_eq!(keys.current(), "k2");
    assert_eq!(keys.ids().collect::<Vec<_>>(), ["k2", "k1"]);
    assert!(!format!("{keys:?}").contains(KEY_A));

    for (text, problem) in [
        ("", "entry 1 is not"),
        ("k1", "entry 1 is not"),
        (&format!("bad id:{KEY_A}") as &str, "key ID"),
        (&format!("{}:{KEY_A}", "x".repeat(33)), "key ID"),
        (&format!("k1:{KEY_A},k1:{KEY_B}"), "listed twice"),
        ("k1:not-base64!", "not base64"),
        ("k1:AAEC", "not 32 bytes"),
    ] {
        let error = Keys::parse(text).expect_err(text);
        assert!(error.contains(problem), "{text}: {error}");
        assert!(!error.contains(KEY_A) && !error.contains(KEY_B));
    }
}

#[test]
fn a_value_opens_only_for_its_own_row_and_owner() {
    let keys = test_keys(&format!("k1:{KEY_A}"));
    let (id, owner) = (Uuid::new_v4(), Uuid::new_v4());
    let sealed = seal(&keys, id, owner, "xoxb-secret").expect("seal");
    assert_eq!(sealed.key_id, "k1");
    assert!(!sealed.ciphertext.windows(11).any(|w| w == b"xoxb-secret"));
    let open_as = |id, owner| open(&keys, id, owner, "k1", &sealed.nonce, &sealed.ciphertext);
    assert_eq!(open_as(id, owner).expect("open").as_str(), "xoxb-secret");
    // Copied to another owner or another ID, the row does not decrypt.
    assert!(matches!(
        open_as(id, Uuid::new_v4()),
        Err(AppError::Unavailable(_))
    ));
    assert!(matches!(
        open_as(Uuid::new_v4(), owner),
        Err(AppError::Unavailable(_))
    ));
    // Each seal takes a fresh nonce.
    assert_ne!(
        seal(&keys, id, owner, "xoxb-secret").expect("seal").nonce,
        sealed.nonce
    );
}

#[test]
fn a_row_on_a_missing_key_names_the_key_and_never_the_value() {
    let old = test_keys(&format!("old:{KEY_A}"));
    let new = test_keys(&format!("new:{KEY_B}"));
    let (id, owner) = (Uuid::new_v4(), Uuid::new_v4());
    let sealed = seal(&old, id, owner, "value-123").expect("seal");
    let Err(AppError::Unavailable(message)) = open(
        &new,
        id,
        owner,
        &sealed.key_id,
        &sealed.nonce,
        &sealed.ciphertext,
    ) else {
        panic!("a missing key is unavailable");
    };
    assert!(message.contains("key `old` is missing"), "{message}");
    assert!(!message.contains("value-123"));
}

#[test]
fn references_have_their_own_form() {
    let id = Uuid::new_v4();
    assert_eq!(reference(id), format!("studio-secret-{id}"));
    assert_eq!(row_id(&reference(id)).expect("id"), id);
    for google in [
        format!("system-project-{id}-v3"),
        format!("system-project-{id}-{id}"),
        "studio-secret-x".into(),
    ] {
        assert!(row_id(&google).is_err(), "{google}");
    }
    assert!(!is_reference(&format!("system-project-{id}-v3")));
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_app_secrets_store_read_revoke_and_rotate() -> anyhow::Result<()> {
    studio_db::test_util::isolated("app_secrets", |pool| async move {
        let first = test_keys(&format!("k1:{KEY_A}"));
        let (owner, other) = (Uuid::new_v4(), Uuid::new_v4());
        let reference = store_with(&pool, &first, owner, Uuid::new_v4(), "token-one", None).await?;
        assert_eq!(
            read_with(&pool, &first, owner, &reference).await?.as_str(),
            "token-one"
        );
        // Another owner is refused, even with the right reference.
        assert!(matches!(
            read_with(&pool, &first, other, &reference).await,
            Err(AppError::Forbidden)
        ));
        let stored: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM app_secrets")
            .fetch_one(&pool)
            .await?;
        assert!(!stored.windows(9).any(|w| w == b"token-one"));

        // Rotation: the new key first, the old after it; old rows are re-encrypted.
        let rotated = test_keys(&format!("k2:{KEY_B},k1:{KEY_A}"));
        assert_eq!(reencrypt_older(&pool, &rotated).await?, (1, 0));
        assert_eq!(counts(&pool).await?, vec![("k2".to_owned(), 1)]);
        let only_new = test_keys(&format!("k2:{KEY_B}"));
        assert_eq!(
            read_with(&pool, &only_new, owner, &reference)
                .await?
                .as_str(),
            "token-one"
        );

        // A lost key fails reads only; re-entering and revoking still work.
        let lost = test_keys(&format!("k3:{KEY_A}"));
        assert!(matches!(
            read_with(&pool, &lost, owner, &reference).await,
            Err(AppError::Unavailable(m)) if m.contains("key `k2` is missing")
        ));
        let again = store_with(&pool, &lost, owner, Uuid::new_v4(), "token-two", None).await?;
        assert_eq!(
            read_with(&pool, &lost, owner, &again).await?.as_str(),
            "token-two"
        );
        revoke_with(&pool, owner, &reference).await?;
        assert!(matches!(
            read_with(&pool, &only_new, owner, &reference).await,
            Err(AppError::Unavailable(_))
        ));
        Ok(())
    })
    .await
}
