use super::{Document, EvidenceArgs, EvidencePage, INVALID};
use serde_json::{Value, json};
use uuid::Uuid;

const WORKSPACE: Uuid = Uuid::from_u128(1);
const SESSION: Uuid = Uuid::from_u128(2);
const REVISION: Uuid = Uuid::from_u128(3);

fn page() -> Value {
    json!({
        "schema_version": 2, "source": "cloud", "workspace_id": WORKSPACE,
        "session_id": SESSION, "revision": REVISION, "stale": false,
        "message_view": "conversation",
        "document": {"version": 1, "messages": [
            {"message_id": "first", "parts": [{"part_id": "text"}]}
        ]},
        "page": {"kind": "segment", "next_cursor": null}
    })
}

fn validate(page: &EvidencePage, args: &EvidenceArgs) -> Result<(), String> {
    page.validate(args, WORKSPACE, SESSION, Some(REVISION))
}

#[test]
fn every_read_mode_requires_page_metadata_and_document_version() {
    let mut missing_page = page();
    missing_page.as_object_mut().unwrap().remove("page");
    assert!(serde_json::from_value::<EvidencePage>(missing_page).is_err());

    let valid: EvidencePage = serde_json::from_value(page()).unwrap();
    for (evidence, full, continuation) in [
        (false, false, None),
        (true, false, None),
        (false, true, None),
        (false, false, Some("next".into())),
        (false, true, Some("next".into())),
    ] {
        let args = EvidenceArgs {
            evidence,
            full,
            continuation,
            message_id: None,
            part_id: None,
        };
        validate(&valid, &args).unwrap();
        for version in [None, Some(json!(2))] {
            let mut invalid: EvidencePage = serde_json::from_value(page()).unwrap();
            invalid.document.remove("version");
            if let Some(version) = version {
                invalid.document.insert("version".into(), version);
            }
            assert!(
                validate(&invalid, &args)
                    .unwrap_err()
                    .starts_with("evidence_unavailable:"),
                "{args:?}"
            );
        }
    }
}

#[test]
fn continuation_rejects_a_different_workspace_or_session() {
    let args = EvidenceArgs {
        evidence: false,
        full: true,
        continuation: Some("next".into()),
        message_id: None,
        part_id: None,
    };
    for field in ["workspace_id", "session_id"] {
        let mut body = page();
        body[field] = json!(Uuid::from_u128(4));
        let invalid = serde_json::from_value(body).unwrap();
        assert!(
            validate(&invalid, &args)
                .unwrap_err()
                .starts_with("evidence_unavailable:"),
            "{field}"
        );
    }
}

#[test]
fn ranges_and_fragments_reject_invalid_or_private_paths() {
    let args = EvidenceArgs {
        evidence: true,
        full: false,
        continuation: None,
        message_id: None,
        part_id: None,
    };
    for path in [
        "",
        "messages/0/parts/0/text",
        "/unrecognized_section/0",
        "/native_only/0",
        "/header/native_ids/0",
        "/artifacts/0",
        "/usage/summaries",
        "/messages/first/parts/0/text",
        "/messages/0/parts/01/text",
        "/messages/0/parts/0/input/value/bad~2key",
    ] {
        for (field, item) in [
            ("ranges", json!({"path":path,"start":0})),
            (
                "fragments",
                json!({"path":path,"encoding":"utf8","offset_bytes":0,"data":"private-synthetic-body","complete":false}),
            ),
        ] {
            let mut body = page();
            body["page"][field] = json!([item]);
            let invalid = serde_json::from_value(body).unwrap();
            assert_eq!(
                validate(&invalid, &args).unwrap_err(),
                "Cloud returned invalid evidence paths",
                "{field}: {path}"
            );
        }
    }
}

#[test]
fn full_read_rejects_inconsistent_slices_and_unfinished_fragments() {
    let mut first = page();
    first["page"]["next_cursor"] = json!("next");
    first["page"]["fragments"] = json!([{
        "path":"/messages/0/parts/0/text","encoding":"utf8",
        "offset_bytes":0,"data":"café","complete":false
    }]);
    let mut last = page();
    last["document"]["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"message_id":"second"}));
    last["page"]["ranges"] = json!([{"path":"/messages","start":0}]);
    last["page"]["fragments"] = json!([{
        "path":"/messages/0/parts/0/text","encoding":"utf8",
        "offset_bytes":5,"data":" ☕","complete":true
    }]);
    let join = |last: Value| {
        let mut document = Document::default();
        document
            .add(&mut serde_json::from_value(first.clone()).unwrap())
            .unwrap();
        document.add(&mut serde_json::from_value(last).unwrap())?;
        document.finish()
    };
    assert_eq!(
        join(last.clone()).unwrap()["messages"][0]["parts"][0]["text"],
        "café ☕"
    );
    for (path, value) in [
        ("/page/fragments/0/offset_bytes", json!(4)),
        ("/page/fragments/0/complete", json!(false)),
        ("/page/ranges/0/start", json!(u32::MAX)),
        ("/document/messages/1/message_id", json!("first")),
    ] {
        let mut invalid = last.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert_eq!(join(invalid).unwrap_err(), INVALID, "{path}");
    }
}
