use super::*;

#[tokio::test]
async fn reports_only_the_admitted_standard_thread_image() {
    let fixture = crate::test_fixture::fixture().await;
    let config = fixture.app.config.as_ref();
    let image = decide(config, "thread-minion").expect("thread image");
    assert_eq!(
        image,
        StartImage::ThreadImage {
            image: config.thread_image().expect("configured image").to_owned(),
            reason: Reason::StandardImage,
        }
    );
    let header = image.header_value().expect("image header");
    assert_eq!(
        serde_json::from_slice::<StartImage>(header.as_bytes()).expect("header roundtrip"),
        image
    );
    for template in [
        "team-workspace",
        "snap-0123456789abcd",
        "sv-0123456789abcd",
        "snapshot-builder",
    ] {
        assert_eq!(decide(config, template), None);
        assert!(config.placement(template).is_none() || template == "team-workspace");
    }
}
