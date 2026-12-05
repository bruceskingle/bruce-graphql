//! End-to-end tests of the record builder: the types generated from `graphql/records/schema.graphql` by the build
//! script, reading and writing JSON.

include!(concat!(env!("OUT_DIR"), "/records.rs"));

use bruce_graphql::bruce_id::BruceId;
use bruce_graphql::record::{EnumValue, Parsed, Record, RecordEnum, Str};
use bruce_graphql::types::{Int64, Timestamp};
use records::{Colour, Policy, Principal, Reading};

/// A Principal as another system might send it: an ID in the Short form, a field this schema does not know, and white
/// space.
const RECEIVED: &str = r#"{
    "id": "Z-J70-000-058",
    "name": "Ada",
    "created": "2026-12-03T13:18:05.123456789Z",
    "balance": "-9223372036854775808",
    "policies": ["Z-000-000-002", "00000000000000000Z000000001"],
    "colour": "GREEN",
    "type": "person",
    "aliases": ["A", "Ada \"the\" Countess"],
    "address": { "lines": ["1 High Street"] },
    "sponsor": {
        "id": "Z-J70-000-059", "name": "Charles", "created": "1970-01-01T00:00:00.000000000Z", "balance": "0",
        "policies": [], "type": "person"
    },
    "addedInAFutureVersion": true
}"#;

#[test]
fn a_record_is_read_borrowing_from_its_source_which_is_kept() {
    let parsed = Parsed::<Principal>::parse(RECEIVED).unwrap();
    assert_eq!(parsed.source(), RECEIVED);
    assert_eq!(parsed.id, BruceId::from_literal("Z-J70-000-058"));
    assert_eq!(parsed.name, "Ada");
    assert!(parsed.name.is_borrowed());
    assert_eq!(parsed.nickname, None);
    assert_eq!(
        parsed.created,
        "2026-12-03T13:18:05.123456789Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(parsed.balance, Int64(i64::MIN));
    assert_eq!(parsed.policies, vec![Policy::ChineseWall, Policy::OwnersAbsolute]);
    assert_eq!(parsed.colour, Some(Colour::Green));
    assert_eq!(parsed.r#type, "person");
    let aliases = parsed.aliases.as_ref().unwrap();
    assert!(aliases[0].is_borrowed());
    assert!(!aliases[1].is_borrowed(), "a string with escapes is copied");
    assert_eq!(parsed.address.as_ref().unwrap().lines[0], "1 High Street");
    assert_eq!(parsed.sponsor.as_ref().unwrap().name, "Charles");
}

#[test]
fn a_record_is_written_with_canonical_ids_and_without_absent_fields() {
    let principal = Parsed::<Principal>::parse(RECEIVED).unwrap().into_value();
    let written = serde_json::to_string(&principal).unwrap();
    assert!(
        written.starts_with(r#"{"id":"00000000000000000ZJ70000058","name":"Ada","created":"#),
        "{written}"
    );
    assert!(written.contains(r#""policies":["00000000000000000Z000000002","00000000000000000Z000000001"]"#));
    assert!(!written.contains("nickname"), "{written}");
    assert!(!written.contains("addedInAFutureVersion"), "{written}");
    // The record written again differs from what was received, which is why the source is kept.
    assert_ne!(written, RECEIVED);
    let again = Parsed::<Principal>::parse(&written).unwrap().into_value();
    assert_eq!(again, principal);
}

#[test]
fn a_record_can_outlive_its_source() {
    let owned: Principal<'static> = {
        let source = RECEIVED.to_string();
        let principal = Parsed::<Principal>::parse(&source).unwrap().into_value();
        principal.into_owned()
    };
    assert_eq!(owned.name, "Ada");
    assert!(!owned.name.is_borrowed());
    assert_eq!(owned.sponsor.unwrap().name, "Charles");
    assert_eq!(<Principal as Record>::NAME, "Principal");
}

#[test]
fn a_record_can_be_made_in_code() {
    let reading = Reading {
        at: Timestamp::new(0, 0).unwrap(),
        watts: 1.5,
    };
    assert_eq!(
        serde_json::to_string(&reading).unwrap(),
        r#"{"at":"1970-01-01T00:00:00.000000000Z","watts":1.5}"#
    );
    let name: Str = "Grace".into();
    assert_eq!(name.as_str(), "Grace");
}

#[test]
fn an_enum_of_bruce_ids_can_be_chosen_from_and_refuses_other_ids() {
    assert_eq!(Policy::ALL, [Policy::OwnersAbsolute, Policy::ChineseWall]);
    assert_eq!(Policy::ChineseWall.name(), "CHINESE_WALL");
    assert_eq!(Policy::OWNERS_ABSOLUTE_ID.short().unwrap(), "Z-000-000-001");
    assert_eq!(
        Policy::from_bruce_id(&Policy::CHINESE_WALL_ID),
        Some(Policy::ChineseWall)
    );
    let error = serde_json::from_str::<Policy>(r#""Z-000-000-003""#).unwrap_err();
    assert!(error.to_string().contains("is not a Policy"), "{error}");
}

#[test]
fn values_hold_each_value_with_its_details_in_the_schema_order() {
    assert_eq!(
        Policy::VALUES[1],
        EnumValue {
            value: Policy::ChineseWall,
            name: "CHINESE_WALL",
            description: Some("Members may not read across a Chinese Wall."),
            serialized: "00000000000000000Z000000002",
        }
    );
    assert_eq!(
        Colour::VALUES[0],
        EnumValue {
            value: Colour::Red,
            name: "RED",
            description: None,
            serialized: "RED"
        }
    );
    assert!(Policy::VALUES.iter().map(|v| v.value).eq(Policy::ALL));
    assert!(Colour::VALUES.iter().map(|v| v.value).eq(Colour::ALL));
}

#[test]
fn serialized_is_exactly_what_json_holds_for_every_kind_of_enum() {
    for v in Policy::VALUES {
        assert_eq!(
            serde_json::to_string(&v.value).unwrap(),
            format!("\"{}\"", v.serialized)
        );
        assert_eq!(BruceId::parse_str(v.serialized), Ok(v.value.bruce_id()));
    }
    for v in Colour::VALUES {
        assert_eq!(
            serde_json::to_string(&v.value).unwrap(),
            format!("\"{}\"", v.serialized)
        );
    }
}

/// A user interface's list of choices, written once for any enum through `RecordEnum`.
fn choices<E: RecordEnum>() -> Vec<String> {
    E::VALUES
        .iter()
        .map(|v| format!("{}: {}", v.name, v.description.unwrap_or("")))
        .collect()
}

#[test]
fn any_enum_can_be_offered_through_record_enum() {
    assert_eq!(
        choices::<Policy>(),
        [
            "OWNERS_ABSOLUTE: Owners have absolute control.",
            "CHINESE_WALL: Members may not read across a Chinese Wall."
        ]
    );
    assert_eq!(choices::<Colour>(), ["RED: ", "GREEN: "]);
    assert_eq!(<Policy as RecordEnum>::NAME, "Policy");
    assert!(<Policy as RecordEnum>::DESCRIPTION
        .unwrap()
        .starts_with("A Policy a Domain may adopt"));
}

#[test]
fn missing_required_fields_and_bad_values_are_refused() {
    assert!(Parsed::<Principal>::parse(r#"{"name":"Ada"}"#).is_err());
    let bad_balance = RECEIVED.replace(r#""-9223372036854775808""#, "12");
    assert!(Parsed::<Principal>::parse(&bad_balance).is_err());
}
