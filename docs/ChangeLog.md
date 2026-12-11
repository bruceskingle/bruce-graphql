# ChangeLog

# Release 0.7.0

## New

- **Records,** `Builder::with_records`: a Rust type for every type, interface and enum in a schema, with no queries,
  for JSON documents an application stores, signs and exchanges, such as bruce-db's records. Queries can share the
  builder, and their output is unchanged. See the README's "Records".
  - **Immutable records with builders:** fields are read through methods, and a record is made by reading it or with
    `Foo::builder()`, whose `build()` reports every required field not given, with its path; `to_builder()` copies a
    record, e.g. to make its next version.
  - **Interfaces,** as an enum of the types which implement them, told apart in JSON by `__typename`, with a method for
    each of the interface's fields. The builder checks that each type has every field of its interface, with the same
    type.
  - **Unknown variants,** `@bruce_allow_unknown_variants`, for an interface which others may implement in schemas of
    their own: a record of a type the schema does not define is read as a type the directive names, which holds its
    typename, the interface's fields and its JSON, and is written back whole.
  - **Enums** with `ALL`, `name()` and `VALUES`, each value with its name, description and the text it is written as,
    and the `RecordEnum` trait, so that code such as a user interface can offer any enum's values.
  - **Enums of literals,** `Builder::with_literal`: an enum whose values are literals of a type from another crate,
    such as Bruce IDs, given by a directive on each value and checked when the build script runs.
  - **Keys and links,** `@bruce_key` and `@bruce_link`: a record refers to another by one of its keys, set from the
    record or the key and followed through a store.
  - **Stores,** `bruce_graphql::store`: the `Store` trait, which needs no particular async runtime, `MemoryStore`, for
    tests, and `CachedStore`, a cache of weak references through which stored records follow their links.
  - **Names are the developer's:** every name in the generated code comes from the schema or from the build script,
    and a clash is a build error, never a renaming. See the README's "Names".
- **Scalars for records:** `Int64` and `UInt64`, written as decimal strings so that every value survives JavaScript,
  and `Timestamp`, to the nanosecond, written as RFC 3339 in UTC.
- **Bruce IDs,** re-exported from the bruce-id crate as `bruce_graphql::bruce_id`, with serde and serde_json, so that
  an application using generated records needs no dependency of its own on them.

# Release 0.6.0

## Fixed

- The generated code has no clippy warnings when an app includes it in a private module, as clippy then checks it
  more strictly: an enum made from an interface or union, whose variants are named after the schema's types, e.g.
  `StandardTariff` and `DayNightTariff`, or an enum whose values share a prefix or suffix, no longer fails
  `enum_variant_names`.

# Release 0.5.0

The first release on crates.io. Earlier versions, released on GitHub only, were called `sparko_graphql` and
`sparko_graphql_builder`.

## New

- `bruce-graphql`, the runtime: requests and authenticated requests, with progress reports, errors which say what the
  server said briefly, with secrets redacted from verbose output, and the types the generated code uses, e.g. dates,
  times, currencies, and pages of edges.
- `bruce-graphql-builder`, the code generator, run from a build script, which writes Rust types for each query's
  variables and response from a GraphQL schema and the queries an app makes.

## Improved

- The generated code has no clippy warnings, e.g. `is_none()` rather than `if let None`, so that an app which
  includes it can be checked with clippy.
- The generated code has no debugging comments left in it, and the builder prints less while it runs.
- `PageOf`, `ForwardPageOf` and `ReversePageOf` have `is_empty`, beside `len`.
