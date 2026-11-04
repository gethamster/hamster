use super::*;
use credential_driver_server::CredentialDriver;
use proto::openshell::datamodel::v1::CredentialHandle;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Authority {
    calls: AtomicUsize,
    extra: bool,
}
#[async_trait]
impl Source for Authority {
    async fn resolve(
        &self,
        workspace: &str,
        provider: &str,
        keys: &[String],
        _: u64,
    ) -> Result<HashMap<String, proto::openshell::v1::ProviderCredentialValue>, Status> {
        assert_eq!(workspace, "tenant-a");
        assert_eq!(provider, "member-provider");
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut result = keys
            .iter()
            .map(|key| {
                (
                    key.clone(),
                    proto::openshell::v1::ProviderCredentialValue {
                        value: "rotated-runtime-value".into(),
                        expiration_time: None,
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        if self.extra {
            result.insert(
                "UNREQUESTED".into(),
                proto::openshell::v1::ProviderCredentialValue::default(),
            );
        }
        Ok(result)
    }
}
fn store_request() -> StoreCredentialRequest {
    StoreCredentialRequest {
        provider: "member-provider".into(),
        workspace: "tenant-a".into(),
        provider_id: "ed1d3323-9f98-49b0-a6f8-62b2d13ac6e1".into(),
        credential_key: "ACCESS_TOKEN".into(),
        value: "openshell:shared-credential".into(),
        ..Default::default()
    }
}
async fn reference(relay: &Relay) -> CredentialHandle {
    relay
        .store_credential(Request::new(store_request()))
        .await
        .unwrap()
        .into_inner()
        .handle
        .unwrap()
}
fn resolve_request(handle: CredentialHandle) -> ResolveCredentialRequest {
    let store = store_request();
    ResolveCredentialRequest {
        request_id: "read-1".into(),
        provider: store.provider,
        workspace: store.workspace,
        provider_id: store.provider_id,
        credential_key: store.credential_key,
        handle: Some(handle),
    }
}
#[tokio::test]
async fn references_survive_restart_and_never_store_values() {
    let directory = tempfile::tempdir().unwrap();
    let source = Arc::new(Authority {
        calls: AtomicUsize::new(0),
        extra: false,
    });
    let relay = Relay::new(source.clone(), directory.path().join("refs"), 300).unwrap();
    let handle = reference(&relay).await;
    assert_eq!(handle, reference(&relay).await);
    let restored = Relay::new(source, directory.path().join("refs"), 300).unwrap();
    let response = restored
        .resolve_credentials(Request::new(ResolveCredentialsRequest {
            credentials: vec![resolve_request(handle)],
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(response.credentials[0].value, "rotated-runtime-value");
    for entry in std::fs::read_dir(directory.path().join("refs")).unwrap() {
        let bytes = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!bytes.contains("shared-credential") && !bytes.contains("rotated-runtime-value"));
    }
}
#[tokio::test]
async fn raw_secrets_and_foreign_scopes_are_rejected_before_source_reads() {
    let directory = tempfile::tempdir().unwrap();
    let source = Arc::new(Authority {
        calls: AtomicUsize::new(0),
        extra: false,
    });
    let relay = Relay::new(source.clone(), directory.path().join("refs"), 300).unwrap();
    let mut raw = store_request();
    raw.value = "actual-refresh-secret".into();
    assert_eq!(
        relay
            .store_credential(Request::new(raw))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::InvalidArgument
    );
    let mut request = resolve_request(reference(&relay).await);
    request.workspace = "tenant-b".into();
    assert_eq!(
        relay
            .resolve_credentials(Request::new(ResolveCredentialsRequest {
                credentials: vec![request]
            }))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::PermissionDenied
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn deletion_is_durable_idempotent_and_never_deletes_the_source() {
    let directory = tempfile::tempdir().unwrap();
    let source = Arc::new(Authority {
        calls: AtomicUsize::new(0),
        extra: false,
    });
    let relay = Relay::new(source.clone(), directory.path().join("refs"), 300).unwrap();
    let handle = reference(&relay).await;
    let original = store_request();
    let deletion = DeleteCredentialRequest {
        provider: original.provider,
        workspace: original.workspace,
        provider_id: original.provider_id,
        credential_key: original.credential_key,
        handle: Some(handle.clone()),
    };
    relay
        .delete_credential(Request::new(deletion.clone()))
        .await
        .unwrap();
    let restored = Relay::new(source.clone(), directory.path().join("refs"), 300).unwrap();
    restored
        .delete_credential(Request::new(deletion))
        .await
        .unwrap();
    assert_eq!(
        restored
            .resolve_credentials(Request::new(ResolveCredentialsRequest {
                credentials: vec![resolve_request(handle)]
            }))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::NotFound
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn mismatched_upstream_keys_reject_the_whole_batch() {
    let directory = tempfile::tempdir().unwrap();
    let relay = Relay::new(
        Arc::new(Authority {
            calls: AtomicUsize::new(0),
            extra: true,
        }),
        directory.path().join("refs"),
        300,
    )
    .unwrap();
    let request = resolve_request(reference(&relay).await);
    assert_eq!(
        relay
            .resolve_credentials(Request::new(ResolveCredentialsRequest {
                credentials: vec![request]
            }))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::DataLoss
    );
}
#[tokio::test]
async fn duplicate_correlations_are_rejected_without_refresh() {
    let directory = tempfile::tempdir().unwrap();
    let source = Arc::new(Authority {
        calls: AtomicUsize::new(0),
        extra: false,
    });
    let relay = Relay::new(source.clone(), directory.path().join("refs"), 300).unwrap();
    let request = resolve_request(reference(&relay).await);
    assert_eq!(
        relay
            .resolve_credentials(Request::new(ResolveCredentialsRequest {
                credentials: vec![request.clone(), request]
            }))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::InvalidArgument
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
}
