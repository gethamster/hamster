//! Security regressions for the local quick-xml dependency backport.
use serde::Deserialize;
#[derive(Debug, Deserialize)]
struct Listing {
    #[serde(rename = "Key")]
    key: String,
}
#[test]
fn ordinary_cloud_xml_remains_compatible() {
    let value: Listing =
        quick_xml::de::from_str("<Listing><Key>example/object</Key></Listing>").unwrap();
    assert_eq!(value.key, "example/object");
}
#[test]
fn excessive_namespaces_are_rejected() {
    let attributes = (0..300)
        .map(|i| format!(" xmlns:n{i}=\"urn:{i}\""))
        .collect::<String>();
    let body = format!("<Listing{attributes}><Key>value</Key></Listing>");
    assert!(quick_xml::de::from_str::<Listing>(&body).is_err());
}
#[test]
fn duplicate_attributes_are_rejected() {
    let attributes = (0..10000)
        .map(|i| format!(" a{i}=\"x\""))
        .collect::<String>();
    let body = format!("<Listing{attributes} a9999=\"duplicate\"><Key>value</Key></Listing>");
    assert!(quick_xml::de::from_str::<Listing>(&body).is_err());
}
#[test]
fn external_entities_cannot_read_files() {
    let body="<!DOCTYPE Listing [<!ENTITY xxe SYSTEM 'file:///etc/passwd'>]><Listing><Key>&xxe;</Key></Listing>";
    assert!(quick_xml::de::from_str::<Listing>(body).is_err());
}
