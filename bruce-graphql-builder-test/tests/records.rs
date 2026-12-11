//! End-to-end tests of `with_records`: the types generated from `graphql/records/schema.graphql` by the build
//! script, reading and writing JSON.

include!(concat!(env!("OUT_DIR"), "/data.rs"));

use bruce_graphql::bruce_id::BruceId;
use bruce_graphql::record::{EnumValue, RecordEnum};
use bruce_graphql::store::{block_on, CachedStore, Key, MemoryStore, StoreError};
use bruce_graphql::types::{Int64, Timestamp};
use data::records::{
    Address, Binding, Colour, DiscretionBinding, Policy, Principal, PrincipalBuilder, PrincipalRecord, Reading,
    ReadingRecord, Record, StoredPrincipal, StoredRecord, UnknownBinding,
};
use std::sync::Arc;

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
    "addedInAFutureVersion": true
}"#;

#[test]
fn a_record_is_read_as_another_system_sent_it() {
    let parsed: Principal = serde_json::from_str(RECEIVED).unwrap();
    assert_eq!(*parsed.id(), BruceId::from_literal("Z-J70-000-058"));
    assert_eq!(parsed.name(), "Ada");
    assert_eq!(parsed.nickname(), None);
    assert_eq!(
        *parsed.created(),
        "2026-12-03T13:18:05.123456789Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(*parsed.balance(), Int64(i64::MIN));
    assert_eq!(parsed.policies(), vec![Policy::ChineseWall, Policy::OwnersAbsolute]);
    assert_eq!(parsed.colour(), Some(&Colour::Green));
    assert_eq!(parsed.r#type(), "person");
    let aliases = parsed.aliases().unwrap();
    assert_eq!(aliases[1], "Ada \"the\" Countess");
    assert_eq!(parsed.address().unwrap().lines()[0], "1 High Street");
}

#[test]
fn a_record_is_written_with_canonical_ids_and_without_absent_fields() {
    let principal: Principal = serde_json::from_str(RECEIVED).unwrap();
    let written = serde_json::to_string(&principal).unwrap();
    assert!(
        written.starts_with(r#"{"id":"00000000000000000ZJ70000058","name":"Ada","created":"#),
        "{written}"
    );
    assert!(written.contains(r#""policies":["00000000000000000Z000000002","00000000000000000Z000000001"]"#));
    assert!(!written.contains("nickname"), "{written}");
    assert!(!written.contains("addedInAFutureVersion"), "{written}");
    // The record written again differs from what was received, which is why a text which is signed or hashed is
    // carried as a string value and checked over those bytes, never over the record written again.
    assert_ne!(written, RECEIVED);
    let again: Principal = serde_json::from_str(&written).unwrap();
    assert_eq!(again, principal);
}

#[test]
fn a_record_can_be_shared_between_threads() {
    let principal: Principal = serde_json::from_str(RECEIVED).unwrap();
    let shared = std::sync::Arc::new(principal);
    let other = std::sync::Arc::clone(&shared);
    let name = std::thread::spawn(move || other.name().to_string()).join().unwrap();
    assert_eq!(name, "Ada");
    assert_eq!(shared.address().unwrap().lines()[0], "1 High Street");
}

#[test]
fn a_record_can_be_made_in_code() {
    let reading = Reading::builder()
        .with_at(Timestamp::new(0, 0).unwrap())
        .with_watts(1.5)
        .build()
        .unwrap();
    assert_eq!(
        serde_json::to_string(&reading).unwrap(),
        r#"{"at":"1970-01-01T00:00:00.000000000Z","watts":1.5}"#
    );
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
    assert!(serde_json::from_str::<Principal>(r#"{"name":"Ada"}"#).is_err());
    let bad_balance = RECEIVED.replace(r#""-9223372036854775808""#, "12");
    assert!(serde_json::from_str::<Principal>(&bad_balance).is_err());
}

/// A stored Principal, with its typename first.
const STORED: &str = r#"{"__typename":"PrincipalRecord","objectId":"00000000000000000ZJ70000058","versionId":"00000000000000000ZJ70000059","payload":{"id":"00000000000000000ZJ70000058","name":"Ada","created":"2026-12-03T13:18:05.123456789Z","balance":"1","policies":[],"type":"person"}}"#;

#[test]
fn a_type_which_implements_an_interface_is_written_with_its_typename_first_and_read_back() {
    let record: PrincipalRecord = serde_json::from_str(STORED).unwrap();
    assert_eq!(*record.object_id(), BruceId::from_literal("Z-J70-000-058"));
    assert_eq!(record.author(), None);
    assert_eq!(record.payload().name(), "Ada");
    // Written out again it is the same text, the absent author left out.
    assert_eq!(serde_json::to_string(&record).unwrap(), STORED);
}

#[test]
fn reading_a_type_which_implements_an_interface_checks_its_typename() {
    let error = serde_json::from_str::<ReadingRecord>(STORED).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("expected a ReadingRecord, found a PrincipalRecord"),
        "{error:#}"
    );
    let untyped = STORED.replace(r#""__typename":"PrincipalRecord","#, "");
    let error = serde_json::from_str::<PrincipalRecord>(&untyped).unwrap_err();
    assert!(error.to_string().contains("missing field `__typename`"), "{error:#}");
}

#[test]
fn an_interface_reads_whichever_type_its_typename_names() {
    let any: Record = serde_json::from_str(STORED).unwrap();
    assert_eq!(any.typename(), "PrincipalRecord");
    assert_eq!(any.object_id(), &BruceId::from_literal("Z-J70-000-058"));
    assert_eq!(any.author(), None);
    let Record::PrincipalRecord(principal) = &any else {
        panic!("not a PrincipalRecord: {any:?}");
    };
    assert_eq!(principal.payload().name(), "Ada");
    assert_eq!(serde_json::to_string(&any).unwrap(), STORED);

    let reading = ReadingRecord::builder()
        .with_object_id(BruceId::from_literal("Z-J70-000-060"))
        .with_version_id(BruceId::from_literal("Z-J70-000-061"))
        .with_author(BruceId::from_literal("Z-J70-000-058"))
        .with_payload(
            Reading::builder()
                .with_at("2026-12-06T12:00:00.000000000Z".parse::<Timestamp>().unwrap())
                .with_watts(1500.0),
        )
        .build()
        .unwrap();
    let json = serde_json::to_string(&reading).unwrap();
    assert!(json.starts_with(r#"{"__typename":"ReadingRecord","#), "{json}");
    let any: Record = serde_json::from_str(&json).unwrap();
    assert_eq!(any.typename(), "ReadingRecord");
    assert_eq!(Record::TYPENAMES, ["PrincipalRecord", "ReadingRecord"]);
    let back = ReadingRecord::try_from(any).unwrap();
    assert_eq!(back, reading);
    assert!(PrincipalRecord::try_from(Record::from(reading)).is_err());

    let error = serde_json::from_str::<Record>(r#"{"__typename":"GhostRecord"}"#).unwrap_err();
    assert!(error.to_string().contains("unknown variant `GhostRecord`"), "{error:#}");
}

/// The Bruce ID `Z-J70-000-n`, for tests.
fn id(n: u32) -> BruceId {
    BruceId::from_literal(&format!("Z-J70-000-{n:03}"))
}

/// A builder of a Principal with every required field.
fn principal(n: u32, name: &str) -> PrincipalBuilder {
    Principal::builder()
        .with_id(id(n))
        .with_name(name)
        .with_created(Timestamp::new(0, 0).unwrap())
        .with_balance(Int64(0))
        .with_type("person")
}

/// A stored Principal's record, version `version` of object `n`.
fn principal_record(n: u32, version: u32, payload: PrincipalBuilder) -> PrincipalRecord {
    PrincipalRecord::builder()
        .with_object_id(id(n))
        .with_version_id(id(version))
        .with_payload(payload)
        .build()
        .unwrap()
}

#[test]
fn a_builder_reports_every_missing_field_by_its_path() {
    let error = PrincipalRecord::builder()
        .with_object_id(id(1))
        .with_payload(Principal::builder().with_name("Ada").with_address(Address::builder()))
        .build()
        .unwrap_err();
    assert_eq!(error.record, "PrincipalRecord");
    // Required lists which are not given are empty, e.g. policies and the address's lines.
    assert_eq!(
        error.missing,
        [
            "versionId",
            "payload.id",
            "payload.created",
            "payload.balance",
            "payload.type"
        ]
    );
    assert_eq!(
        error.to_string(),
        "a PrincipalRecord needs versionId, payload.id, payload.created, payload.balance, payload.type"
    );
}

#[test]
fn a_record_is_changed_through_a_builder_which_holds_its_parts_as_builders() {
    let first = principal_record(1, 2, principal(1, "Ada"));

    let mut builder = first.to_builder();
    builder.set_version_id(id(3));
    builder
        .payload()
        .set_name("Ada Lovelace")
        .add_aliases("Countess")
        .clear_nickname();
    builder.payload().address().add_lines("1 High Street");
    let second = builder.build().unwrap();
    assert_eq!(*second.version_id(), id(3));
    assert_eq!(second.payload().name(), "Ada Lovelace");
    assert_eq!(second.payload().aliases(), Some(&[String::from("Countess")][..]));
    assert_eq!(second.payload().address().unwrap().lines()[0], "1 High Street");
    assert_eq!(
        first.payload().name(),
        "Ada",
        "the record the builder was made from is unchanged"
    );

    // A part can be given whole, built.
    let third = second
        .into_builder()
        .with_payload(first.payload().clone())
        .build()
        .unwrap();
    assert_eq!(third.payload(), first.payload());
}

#[test]
fn links_are_followed_through_the_store_and_its_cache() {
    let store = CachedStore::new(MemoryStore::new());
    block_on(async {
        let ada = principal_record(1, 2, principal(1, "Ada")).store(&store).await.unwrap();
        let grace = principal_record(
            3,
            4,
            principal(3, "Grace")
                .with_sponsor(&ada)
                .with_delegates([&**ada, &**ada]),
        )
        .store(&store)
        .await
        .unwrap();
        assert_eq!(grace.payload().sponsor_key(), Some(&id(1)));

        // While the record is held, following a link gives the same one.
        let sponsor = grace.payload().sponsor().await.unwrap().unwrap();
        assert!(Arc::ptr_eq(&sponsor, &ada));
        assert!(Arc::ptr_eq(&grace.payload().sponsor_cached().unwrap(), &ada));
        let delegates = grace.payload().delegates().await.unwrap().unwrap();
        assert_eq!(delegates.len(), 2);
        assert!(Arc::ptr_eq(&delegates[1], &ada));

        // Once nothing holds it, it is read from the store again.
        drop((ada, sponsor, delegates));
        assert!(grace.payload().sponsor_cached().is_none());
        let again = grace.payload().sponsor().await.unwrap().unwrap();
        assert_eq!(again.payload().name(), "Ada");

        // A new version replaces the old one under its keys.
        let newer = again.to_builder().with_version_id(id(5)).build().unwrap();
        let newer = newer.store(&store).await.unwrap();
        let sponsor = grace.payload().sponsor().await.unwrap().unwrap();
        assert!(Arc::ptr_eq(&sponsor, &newer));
        assert_eq!(*again.version_id(), id(2), "those holding the old version keep it");
    });
}

#[test]
fn a_link_to_an_interface_gives_whichever_type_is_stored_and_reads_check_the_type() {
    let store = CachedStore::new(MemoryStore::new());
    block_on(async {
        let ada = principal_record(1, 2, principal(1, "Ada")).store(&store).await.unwrap();
        let reading = ReadingRecord::builder()
            .with_object_id(id(10))
            .with_version_id(id(11))
            .with_payload(
                Reading::builder()
                    .with_at(Timestamp::new(0, 0).unwrap())
                    .with_watts(1.0)
                    .with_recorded_by(&Record::from((**ada).clone())),
            )
            .build()
            .unwrap();
        let stored = Record::from(reading).store(&store).await.unwrap();
        assert_eq!(stored.typename(), "ReadingRecord");
        let StoredRecord::ReadingRecord(reading) = stored else {
            panic!("not a ReadingRecord: {stored:?}");
        };
        let by = reading.payload().recorded_by().await.unwrap().unwrap();
        let StoredRecord::PrincipalRecord(by) = by else {
            panic!("not a PrincipalRecord: {by:?}");
        };
        assert!(Arc::ptr_eq(&by, &ada));

        // Ada's key read as a ReadingRecord is refused by its typename, and a key with no record is not found.
        let key = Key::new("Record", "objectId", &id(1)).unwrap();
        let error = store.load::<ReadingRecord>(key).await.unwrap_err();
        let cause = std::error::Error::source(&error).unwrap().to_string();
        assert!(
            cause.contains("expected a ReadingRecord, found a PrincipalRecord"),
            "{cause}"
        );
        let key = Key::new("Record", "objectId", &id(99)).unwrap();
        let error = store.load::<PrincipalRecord>(key).await.unwrap_err();
        assert!(matches!(error, StoreError::NotFound(_)), "{error}");
    });
}

/// Following a link gives a future which can be sent between threads, e.g. to run on a multi-threaded runtime.
#[allow(dead_code)]
fn link_futures_can_be_sent(stored: &StoredPrincipal<'_>) {
    fn send<T: Send>(_: T) {}
    send(stored.sponsor());
    send(stored.delegates());
}

mod one_builder {
    include!(concat!(env!("OUT_DIR"), "/combined.rs"));

    /// One builder generates a query's types and the records, from the same schema, side by side.
    #[test]
    fn queries_and_records_come_from_one_builder() {
        let note = combined::records::Note::builder()
            .with_title("Hello")
            .with_words(1)
            .build()
            .unwrap();
        assert_eq!(serde_json::to_string(&note).unwrap(), r#"{"title":"Hello","words":1}"#);
        let _query = combined::note::note::Query::new();
    }
}

/// A Binding of the Discretion Policy, which the schema defines.
const DISCRETION: &str = r#"{"__typename":"DiscretionBinding","id":"00000000000000000100001000A","policy":"000000000000000001000001000","critical":true,"deciders":["000000000000000001000000001"],"decision":"allocation"}"#;

/// A Binding of another publisher's Policy, whose type the schema does not define, with a field of its own.
const ACME: &str = r#"{"__typename":"AcmeExportBinding","id":"Z-J70-000-0B1","policy":"Z-J70-000-0B0","critical":false,"changeRequires":"Z-J70-000-0B2","exportTo":["https://example.com"]}"#;

#[test]
fn an_interface_allowing_unknown_variants_reads_a_type_it_defines_as_that_type() {
    let binding: Binding = serde_json::from_str(DISCRETION).unwrap();
    assert_eq!(binding.typename(), "DiscretionBinding");
    let Binding::DiscretionBinding(discretion) = &binding else {
        panic!("{binding:?} is not a DiscretionBinding");
    };
    assert_eq!(discretion.deciders(), [BruceId::parse_str("1-000-000-001").unwrap()]);
    assert!(binding.critical());
    assert_eq!(serde_json::to_string(&binding).unwrap(), DISCRETION);
}

#[test]
fn an_interface_reads_a_type_it_does_not_define_as_its_unknown_variant_and_keeps_it_whole() {
    let binding: Binding = serde_json::from_str(ACME).unwrap();
    assert_eq!(binding.typename(), "AcmeExportBinding");
    assert!(!binding.critical());
    assert_eq!(binding.policy(), &BruceId::parse_str("Z-J70-000-0B0").unwrap());
    assert_eq!(
        binding.change_requires(),
        Some(&BruceId::parse_str("Z-J70-000-0B2").unwrap())
    );
    let unknown = UnknownBinding::try_from(binding.clone()).unwrap();
    // The fields are named as the schema's directive says.
    assert_eq!(unknown.type_name(), "AcmeExportBinding");
    assert_eq!(unknown.source()["exportTo"][0], "https://example.com");
    assert!(DiscretionBinding::try_from(binding.clone()).is_err());
    // Written back as it was read, its own field included.
    let written: serde_json::Value = serde_json::from_str(&serde_json::to_string(&binding).unwrap()).unwrap();
    assert_eq!(written, serde_json::from_str::<serde_json::Value>(ACME).unwrap());
}

#[test]
fn an_unknown_variant_still_needs_a_typename_and_the_interface_s_fields() {
    let untyped = ACME.replace(r#""__typename":"AcmeExportBinding","#, "");
    let error = serde_json::from_str::<Binding>(&untyped).unwrap_err();
    assert!(error.to_string().contains("missing field `__typename`"), "{error:#}");
    let without_critical = ACME.replace(r#""critical":false,"#, "");
    let error = serde_json::from_str::<Binding>(&without_critical).unwrap_err();
    assert!(error.to_string().contains("missing field `critical`"), "{error:#}");
    // A type the schema defines is checked as that type, and is not taken as unknown when it is wrong.
    let without_deciders = DISCRETION.replace(r#""deciders":["000000000000000001000000001"],"#, "");
    assert!(serde_json::from_str::<Binding>(&without_deciders).is_err());
}
