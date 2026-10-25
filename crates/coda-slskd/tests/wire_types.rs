//! Wire types against slskd's own OpenAPI spec and captured 0.26.1 JSON.

use std::collections::BTreeSet;

use coda_slskd::types::ATTR_TYPE_UNKNOWN;
use coda_slskd::{
    DirectoryListing, GoldenFixture, SearchRequest, SlskdFile, SlskdSearch, SlskdSearchResponse,
};
use serde_json::{Value, json};

fn spec_properties(schema: &str) -> BTreeSet<String> {
    let spec: Value =
        serde_json::from_str(include_str!("../slskd-openapi.json")).expect("spec parses");
    spec["components"]["schemas"][schema]["properties"]
        .as_object()
        .unwrap_or_else(|| panic!("{schema} missing from spec"))
        .keys()
        .cloned()
        .collect()
}

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

#[test]
fn search_request_sends_only_spec_fields() {
    // The spec sets additionalProperties: false, so an unknown key is a 400.
    let sent = keys(&serde_json::to_value(SearchRequest::new("x")).unwrap());
    assert_eq!(sent, spec_properties("slskd.Search.API.SearchRequest"));
}

#[test]
fn file_and_directory_fields_match_spec() {
    let file = json!({"code": 1, "filename": "a", "size": 1});
    let file: SlskdFile = serde_json::from_value(file).unwrap();
    assert_eq!(
        keys(&serde_json::to_value(&file).unwrap()),
        spec_properties("Soulseek.File")
    );
    let dir = DirectoryListing {
        name: "d".into(),
        file_count: 0,
        files: vec![],
    };
    assert_eq!(
        keys(&serde_json::to_value(&dir).unwrap()),
        spec_properties("Soulseek.Directory")
    );
}

#[test]
fn attribute_types_parse_by_name_and_nulls_become_empty() {
    // slskd serialises enums by name; the spec marks these fields nullable.
    let resp = json!({
        "username": "klokp", "token": 3, "hasFreeUploadSlot": true,
        "uploadSpeed": 120000, "queueLength": 0, "fileCount": 1,
        "lockedFileCount": 0, "lockedFiles": null,
        "files": [{
            "code": 1, "filename": "@@klokp\\Artists\\P\\Pepo Galán\\01.flac",
            "size": 31000000, "extension": "flac", "attributeCount": 4,
            "attributes": [
                {"type": "Length", "value": 241},
                {"type": "SampleRate", "value": 44100},
                {"type": "BitDepth", "value": 16},
                {"type": "VariableBitRate", "value": 0}
            ],
            "bitRate": null, "length": 241, "isVariableBitRate": false,
            "sampleRate": 44100, "bitDepth": 16
        }, {
            "code": 1, "filename": null, "size": 0, "attributes": null
        }]
    });
    let resp: SlskdSearchResponse = serde_json::from_value(resp).unwrap();

    let types: Vec<(u8, i32)> = resp.files[0]
        .attributes
        .iter()
        .map(|a| (a.attr_type, a.value))
        .collect();
    assert_eq!(types, vec![(1, 241), (4, 44100), (5, 16), (2, 0)]);
    assert_eq!(resp.files[1].filename, "");
    assert!(resp.files[1].attributes.is_empty());
    assert!(resp.locked_files.is_empty());
}

#[test]
fn odd_attributes_never_fail_the_page() {
    // Peers send arbitrary attribute types; one of them must not fail every
    // response in the search.
    let file = |attrs: Value| json!({"code": 1, "filename": "a", "size": 1, "attributes": attrs});
    let resp = json!({
        "username": "p", "token": 1, "hasFreeUploadSlot": true,
        "uploadSpeed": 1, "queueLength": 0,
        "files": [
            file(json!([
                {"type": "Encoder", "value": 1},
                {"type": "Colour", "value": 2},
                {"type": 999, "value": 3},
                {"type": -1, "value": 4},
                {"type": 1.5, "value": 5},
                {"type": 1, "value": 241}
            ])),
            // A value beyond i32 drops just that attribute.
            file(json!([{"type": 0, "value": 5_000_000_000_i64}, {"type": 4, "value": 44100}])),
        ]
    });
    let resp: SlskdSearchResponse = serde_json::from_value(resp).unwrap();
    let attrs = |i: usize| -> Vec<(u8, i32)> {
        resp.files[i]
            .attributes
            .iter()
            .map(|a| (a.attr_type, a.value))
            .collect()
    };
    let u = ATTR_TYPE_UNKNOWN;
    assert_eq!(attrs(0), [(3, 1), (u, 2), (u, 3), (u, 4), (u, 5), (1, 241)]);
    assert_eq!(attrs(1), [(4, 44100)]);
}

#[test]
fn search_parses_captured_get() {
    // Captured from slskd 0.26.1: GET /api/v0/searches/{id}?includeResponses=true
    let raw = r#"{"endedAt":"2026-10-25T05:23:40.3612474Z","fileCount":0,"id":"0fef3255-4e09-4a92-8868-63b0b2c355e0","isComplete":true,"lockedFileCount":0,"responseCount":0,"responses":[],"searchText":"test album","startedAt":"2026-10-25T05:23:40.3612474Z","state":"Completed, Errored","token":0}"#;
    let s: SlskdSearch = serde_json::from_str(raw).unwrap();
    assert_eq!(s.id.to_string(), "0fef3255-4e09-4a92-8868-63b0b2c355e0");
    assert_eq!(s.state, "Completed, Errored");
    assert!(s.is_complete);
    assert_eq!(s.ended_at.as_deref(), Some("2026-10-25T05:23:40.3612474Z"));
}

#[test]
fn golden_fixtures_still_parse() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/golden");
    let mut parsed = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let f: GoldenFixture =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(!f.responses.is_empty(), "{}", path.display());
        parsed += 1;
    }
    assert_eq!(parsed, 50);
}
