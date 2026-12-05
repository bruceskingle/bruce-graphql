//! The record builder: Rust data objects generated from a GraphQL schema alone, with no queries.
//!
//! A query's types are shaped by its selection; a record's are the schema's types themselves, for JSON documents an
//! application stores, signs and exchanges, such as bruce-db's. The two are generated separately, so that neither
//! changes the other's code: this builder works from `graphql_parser`'s schema syntax tree, which keeps the directives
//! a record schema uses, and shares nothing with the query builder but the naming helpers.
//!
//! A record schema holds `type` definitions, `enum` definitions and `scalar` declarations only. Each `type` becomes a
//! struct which borrows its strings from the text it is read from (see `bruce_graphql::record`); each `enum` a Rust
//! enum; each scalar the Rust type given for it with `with_type`, or one of the defaults below. An enum whose every
//! value carries `@bruce_id(id: "...")` is an enum of Bruce IDs, written in JSON as the chosen value's ID in its
//! Canonical form.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::{env, fs, path::Path};

use graphql_parser::schema::{parse_schema, Definition, EnumType, ObjectType, Type, TypeDefinition, Value};
use graphql_parser::Pos;
use indexmap::IndexMap;
use inflections::case::{to_constant_case, to_snake_case};

use crate::utils::to_pascal_case;
use crate::Error;

/// The scalars every record schema may declare without `with_type`, and the runtime types they become.
const DEFAULT_SCALARS: [(&str, &str); 4] = [
    ("Int64", "bruce_graphql::types::Int64"),
    ("UInt64", "bruce_graphql::types::UInt64"),
    ("Timestamp", "bruce_graphql::types::Timestamp"),
    ("BruceId", "bruce_graphql::bruce_id::BruceId"),
];

/// The directive which gives an enum value its Bruce ID.
const BRUCE_ID_DIRECTIVE: &str = "bruce_id";

/// The runtime's string type, which borrows from a record's source.
const STR_TYPE: &str = "bruce_graphql::record::Str<'a>";

/// Rust's keywords, which a field name must not be as it stands.
const KEYWORDS: [&str; 52] = [
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn",
    "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self",
    "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "abstract", "become",
    "box", "do", "final", "macro", "override", "priv", "try", "typeof", "unsized", "virtual", "yield", "gen",
];

/// Builds the record types of one schema, from a build script.
pub struct RecordBuilder {
    model_name: String,
    schema_file_name: Option<String>,
    types: IndexMap<String, String>,
}

/// Starts a record builder, whose output is the module `model_name`, written to `OUT_DIR/<model_name>.rs`.
///
/// ```no_run
/// // build.rs
/// bruce_graphql_builder::records("records")
///     .with_schema("graphql/records/schema.graphql")
///     .build()
///     .unwrap();
/// ```
pub fn records(model_name: impl Into<String>) -> RecordBuilder {
    RecordBuilder {
        model_name: model_name.into(),
        schema_file_name: None,
        types: DEFAULT_SCALARS
            .iter()
            .map(|(name, rust)| (name.to_string(), rust.to_string()))
            .collect(),
    }
}

impl RecordBuilder {
    /// Names the schema file.
    pub fn with_schema(&mut self, file_name: &str) -> &mut RecordBuilder {
        if let Some(schema) = &self.schema_file_name {
            panic!("Multiple schemas defined ({} and {})", schema, file_name);
        }
        self.schema_file_name = Some(file_name.to_string());
        self
    }

    /// Maps a scalar the schema declares to a Rust type, given by its full path, replacing any default.
    ///
    /// The type must own its data, with no lifetime, and serialize as the scalar's JSON.
    pub fn with_type(&mut self, name: &str, fully_qualified_type: &str) -> &mut RecordBuilder {
        self.types.insert(name.into(), fully_qualified_type.into());
        self
    }

    /// Writes the module, and returns its path. A schema with errors gives a module holding a `compile_error!` which
    /// lists them, so that the build stops where the IDE shows it.
    pub fn build(&mut self) -> Result<String, Error> {
        let Some(schema_file_name) = &self.schema_file_name else {
            return Err(Error::BuildFailed("No schema defined".to_string()));
        };
        println!("cargo::rerun-if-changed={}", schema_file_name);
        let schema = fs::read_to_string(schema_file_name).map_err(|reason| Error::FileReadError {
            file_name: schema_file_name.clone(),
            reason,
        })?;

        let code = match self.generate(&schema, schema_file_name) {
            Ok(code) => code,
            Err(errors) => {
                for error in &errors {
                    println!("cargo::warning={}", error);
                }
                let message = errors.join("\n").replace('\\', "\\\\").replace('"', "\\\"");
                format!("compile_error!(\"Errors in the record schema:\\n{}\");\n", message)
            }
        };

        let out_dir = env::var_os("OUT_DIR").unwrap_or_else(|| "/tmp".into());
        let dest_path = Path::new(&out_dir).join(format!("{}.rs", self.model_name));
        fs::write(&dest_path, code).map_err(|reason| Error::FileWriteError {
            file_name: dest_path.to_string_lossy().to_string(),
            reason,
        })?;
        Ok(dest_path.to_string_lossy().to_string())
    }

    /// Generates the module's code from the schema's text, or lists every error in the schema.
    pub fn generate(&self, schema: &str, file_name: &str) -> Result<String, Vec<String>> {
        let document = parse_schema::<String>(schema).map_err(|error| vec![format!("{}: {}", file_name, error)])?;
        let model = Model::new(&document.definitions, &self.types, file_name)?;
        Ok(model.generate(&self.model_name, file_name))
    }
}

/// What a named type in a record schema becomes.
#[derive(Clone)]
enum Kind {
    /// A string, borrowed from the source where it can be.
    Str,
    /// A type which owns its data: a built-in number or Boolean, a mapped scalar, or an enum.
    Plain(String),
    /// A record type, by its schema name.
    Object(String),
}

/// The checked contents of a record schema.
struct Model<'d> {
    file_name: String,
    kinds: HashMap<String, Kind>,
    objects: Vec<&'d ObjectType<'d, String>>,
    enums: Vec<&'d EnumType<'d, String>>,
    /// The record types which hold borrowed data, directly or through another record type.
    borrowing: HashSet<String>,
    /// The enums whose values are Bruce IDs, with each value's ID as the schema spells it and in the Canonical form.
    bruce_id_enums: HashMap<String, Vec<BruceIdText>>,
}

impl<'d> Model<'d> {
    fn new(
        definitions: &'d [Definition<'d, String>],
        types: &IndexMap<String, String>,
        file_name: &str,
    ) -> Result<Self, Vec<String>> {
        let mut errors = Vec::new();
        let at = |pos: &Pos, message: String| format!("{}:{}:{}: {}", file_name, pos.line, pos.column, message);

        let mut kinds: HashMap<String, Kind> = HashMap::new();
        for (name, rust) in [
            ("String", None),
            ("ID", None),
            ("Int", Some("i32")),
            ("Float", Some("f64")),
        ] {
            kinds.insert(
                name.to_string(),
                rust.map_or(Kind::Str, |rust| Kind::Plain(rust.to_string())),
            );
        }
        kinds.insert("Boolean".to_string(), Kind::Plain("bool".to_string()));

        let mut objects = Vec::new();
        let mut enums = Vec::new();
        for definition in definitions {
            let (pos, name, kind) = match definition {
                Definition::DirectiveDefinition(_) => continue,
                Definition::TypeDefinition(TypeDefinition::Scalar(scalar)) => match types.get(&scalar.name) {
                    Some(rust) => (&scalar.position, &scalar.name, Kind::Plain(rust.clone())),
                    None => {
                        errors.push(at(
                            &scalar.position,
                            format!("scalar {} has no Rust type: give it one with with_type", scalar.name),
                        ));
                        continue;
                    }
                },
                Definition::TypeDefinition(TypeDefinition::Object(object)) => {
                    objects.push(object);
                    (&object.position, &object.name, Kind::Object(object.name.clone()))
                }
                Definition::TypeDefinition(TypeDefinition::Enum(enum_type)) => {
                    enums.push(enum_type);
                    (
                        &enum_type.position,
                        &enum_type.name,
                        Kind::Plain(to_pascal_case(&enum_type.name)),
                    )
                }
                Definition::TypeDefinition(other) => {
                    let (pos, what) = match other {
                        TypeDefinition::Interface(t) => (&t.position, "an interface"),
                        TypeDefinition::Union(t) => (&t.position, "a union"),
                        TypeDefinition::InputObject(t) => (&t.position, "an input type"),
                        _ => unreachable!("scalars, objects and enums are matched above"),
                    };
                    errors.push(at(pos, format!("{} is not supported in a record schema", what)));
                    continue;
                }
                Definition::SchemaDefinition(schema) => {
                    errors.push(at(
                        &schema.position,
                        "a record schema has no schema definition".to_string(),
                    ));
                    continue;
                }
                Definition::TypeExtension(_) => {
                    errors.push(format!(
                        "{}: type extensions are not supported in a record schema",
                        file_name
                    ));
                    continue;
                }
            };
            if kinds.insert(name.clone(), kind).is_some() {
                errors.push(at(
                    pos,
                    format!("{} is defined more than once, or is a built-in type", name),
                ));
            }
        }

        let mut model = Model {
            file_name: file_name.to_string(),
            kinds,
            objects,
            enums,
            borrowing: HashSet::new(),
            bruce_id_enums: HashMap::new(),
        };
        model.check_objects(&mut errors, &at);
        model.check_enums(&mut errors, &at);
        if !errors.is_empty() {
            return Err(errors);
        }
        model.find_borrowing();
        Ok(model)
    }

    /// Checks each record type's fields: their types are defined, they take no arguments, and their Rust names are
    /// distinct.
    fn check_objects(&self, errors: &mut Vec<String>, at: &dyn Fn(&Pos, String) -> String) {
        for object in &self.objects {
            if !object.implements_interfaces.is_empty() {
                errors.push(at(
                    &object.position,
                    format!("{} implements an interface, which records do not", object.name),
                ));
            }
            check_directives(errors, at, &object.position, &object.directives, &[]);
            let mut rust_names = HashSet::new();
            for field in &object.fields {
                if !field.arguments.is_empty() {
                    errors.push(at(
                        &field.position,
                        format!("{}.{} takes arguments", object.name, field.name),
                    ));
                }
                check_directives(errors, at, &field.position, &field.directives, &["deprecated"]);
                let name = base_name(&field.field_type);
                if !self.kinds.contains_key(name) {
                    errors.push(at(
                        &field.position,
                        format!("{}.{} has the unknown type {}", object.name, field.name, name),
                    ));
                }
                if !rust_names.insert(field_name(&field.name)) {
                    errors.push(at(
                        &field.position,
                        format!("{}.{} has the same Rust name as another field", object.name, field.name),
                    ));
                }
            }
        }
    }

    /// Checks each enum's values, and records the Bruce IDs of an enum whose values all have one.
    fn check_enums(&mut self, errors: &mut Vec<String>, at: &dyn Fn(&Pos, String) -> String) {
        for enum_type in &self.enums {
            check_directives(errors, at, &enum_type.position, &enum_type.directives, &[]);
            let mut ids = Vec::new();
            let mut variants = HashSet::new();
            for value in &enum_type.values {
                check_directives(
                    errors,
                    at,
                    &value.position,
                    &value.directives,
                    &[BRUCE_ID_DIRECTIVE, "deprecated"],
                );
                if !variants.insert(to_pascal_case(&value.name)) {
                    errors.push(at(
                        &value.position,
                        format!(
                            "{}.{} has the same Rust name as another value",
                            enum_type.name, value.name
                        ),
                    ));
                }
                let Some(directive) = value.directives.iter().find(|d| d.name == BRUCE_ID_DIRECTIVE) else {
                    continue;
                };
                match directive.arguments.as_slice() {
                    [(name, Value::String(id))] if name == "id" => ids.push((value, id.clone())),
                    _ => errors.push(at(
                        &directive.position,
                        format!("@{} takes one argument, id, a string", BRUCE_ID_DIRECTIVE),
                    )),
                }
            }
            if ids.is_empty() {
                continue;
            }
            if ids.len() != enum_type.values.len() {
                errors.push(at(
                    &enum_type.position,
                    format!(
                        "either every value of {} has @{}, or none does",
                        enum_type.name, BRUCE_ID_DIRECTIVE
                    ),
                ));
                continue;
            }
            let mut seen = HashMap::new();
            let mut canonical_ids = Vec::new();
            for (value, id) in &ids {
                let Some(canonical) = canonical_text(id) else {
                    errors.push(at(
                        &value.position,
                        format!(
                            "{}.{}: write the Bruce ID in the Canonical or Short form, not Base64",
                            enum_type.name, value.name
                        ),
                    ));
                    continue;
                };
                if let Some(other) = seen.insert(canonical.clone(), &value.name) {
                    errors.push(at(
                        &value.position,
                        format!("{}.{} has the same Bruce ID as {}", enum_type.name, value.name, other),
                    ));
                }
                canonical_ids.push(BruceIdText {
                    schema: id.clone(),
                    canonical,
                });
            }
            self.bruce_id_enums.insert(enum_type.name.clone(), canonical_ids);
        }
    }

    /// Finds the record types which borrow, repeating until nothing changes, so that cycles of types are covered.
    fn find_borrowing(&mut self) {
        loop {
            let mut changed = false;
            for object in &self.objects {
                if !self.borrowing.contains(&object.name)
                    && object.fields.iter().any(|field| self.has_lifetime(&field.field_type))
                {
                    self.borrowing.insert(object.name.clone());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Whether a field of this type holds borrowed data.
    fn has_lifetime(&self, field_type: &Type<'_, String>) -> bool {
        match &self.kinds[base_name(field_type)] {
            Kind::Str => true,
            Kind::Plain(_) => false,
            Kind::Object(name) => self.borrowing.contains(name),
        }
    }

    /// Whether `from` reaches `to` through fields which are not lists, so that a field of type `from` in `to` would
    /// make `to` infinitely large unless it is boxed.
    fn reaches(&self, from: &str, to: &str) -> bool {
        let mut stack = vec![from.to_string()];
        let mut seen = HashSet::new();
        while let Some(name) = stack.pop() {
            if name == to {
                return true;
            }
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(object) = self.objects.iter().find(|object| object.name == name) {
                for field in &object.fields {
                    if let Some(next) = direct_object(&self.kinds, &field.field_type) {
                        stack.push(next.to_string());
                    }
                }
            }
        }
        false
    }

    /// The Rust type of a field of `owner`.
    fn rust_type(&self, owner: &str, field_type: &Type<'_, String>, top: bool) -> String {
        match field_type {
            Type::NonNullType(inner) => self.rust_inner(owner, inner, top),
            other => format!("Option<{}>", self.rust_inner(owner, other, top)),
        }
    }

    fn rust_inner(&self, owner: &str, field_type: &Type<'_, String>, top: bool) -> String {
        match field_type {
            Type::NamedType(name) => match &self.kinds[name] {
                Kind::Str => STR_TYPE.to_string(),
                Kind::Plain(rust) => rust.clone(),
                Kind::Object(name) => {
                    let lifetime = if self.borrowing.contains(name) { "<'a>" } else { "" };
                    let rust = format!("{}{}", to_pascal_case(name), lifetime);
                    if top && self.reaches(name, owner) {
                        format!("Box<{}>", rust)
                    } else {
                        rust
                    }
                }
            },
            Type::ListType(item) => format!("Vec<{}>", self.rust_type(owner, item, false)),
            Type::NonNullType(inner) => self.rust_inner(owner, inner, top),
        }
    }

    /// An expression which turns `expr`, a field of `owner` of this type, into its owned form.
    fn owned(&self, owner: &str, expr: &str, field_type: &Type<'_, String>, top: bool) -> String {
        if !self.has_lifetime(field_type) {
            return expr.to_string();
        }
        match field_type {
            Type::NonNullType(inner) => self.owned_inner(owner, expr, inner, top),
            other => format!("{}.map(|v| {})", expr, self.owned_inner(owner, "v", other, top)),
        }
    }

    fn owned_inner(&self, owner: &str, expr: &str, field_type: &Type<'_, String>, top: bool) -> String {
        match field_type {
            Type::NamedType(name) => match &self.kinds[name] {
                Kind::Object(object) if top && self.reaches(object, owner) => {
                    format!("Box::new(bruce_graphql::record::Record::into_owned(*{}))", expr)
                }
                Kind::Object(_) => format!("bruce_graphql::record::Record::into_owned({})", expr),
                _ => format!("{}.into_owned()", expr),
            },
            Type::ListType(item) => {
                format!(
                    "{}.into_iter().map(|v| {}).collect()",
                    expr,
                    self.owned(owner, "v", item, false)
                )
            }
            Type::NonNullType(inner) => self.owned_inner(owner, expr, inner, top),
        }
    }

    /// Writes the module.
    fn generate(&self, model_name: &str, schema_file_name: &str) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "// Generated by bruce-graphql-builder's record builder from {}.",
            schema_file_name
        );
        let _ = writeln!(out, "// Change the schema, not this file.\n");
        let _ = writeln!(out, "#[allow(unused, clippy::all)]");
        let _ = writeln!(out, "pub mod {} {{", to_snake_case(model_name));
        for object in &self.objects {
            self.generate_object(&mut out, object);
        }
        for enum_type in &self.enums {
            match self.bruce_id_enums.get(&enum_type.name) {
                Some(ids) => self.generate_bruce_id_enum(&mut out, enum_type, ids),
                None => self.generate_enum(&mut out, enum_type),
            }
        }
        let _ = writeln!(out, "}} // End of the record module {}", to_snake_case(model_name));
        out
    }

    fn generate_object(&self, out: &mut String, object: &ObjectType<'_, String>) {
        let rust_name = to_pascal_case(&object.name);
        let borrows = self.borrowing.contains(&object.name);
        let lifetime = if borrows { "<'a>" } else { "" };

        let default_doc = format!("The `{}` record type of {}.", object.name, self.file_name);
        write_doc(out, "", object.description.as_deref().unwrap_or(&default_doc), None);
        let _ = writeln!(
            out,
            "#[derive(Clone, Debug, PartialEq, bruce_graphql::serde::Serialize, bruce_graphql::serde::Deserialize)]"
        );
        let _ = writeln!(out, "#[serde(crate = \"bruce_graphql::serde\")]");
        let _ = writeln!(out, "pub struct {}{} {{", rust_name, lifetime);
        for field in &object.fields {
            let default_doc = format!("The `{}` field.", field.name);
            write_doc(
                out,
                "    ",
                field.description.as_deref().unwrap_or(&default_doc),
                deprecation(&field.directives),
            );
            let rust_field = field_name(&field.name);
            if rust_field.trim_start_matches("r#") != field.name {
                let _ = writeln!(out, "    #[serde(rename = \"{}\")]", field.name);
            }
            if self.has_lifetime(&field.field_type) {
                let _ = writeln!(out, "    #[serde(borrow)]");
            }
            if !matches!(field.field_type, Type::NonNullType(_)) {
                // A missing field reads as null, and null is left out, so that adding a nullable field to a schema
                // changes nothing in the records written before it.
                let _ = writeln!(out, "    #[serde(default, skip_serializing_if = \"Option::is_none\")]");
            }
            let _ = writeln!(
                out,
                "    pub {}: {},",
                rust_field,
                self.rust_type(&object.name, &field.field_type, true)
            );
        }
        let _ = writeln!(out, "}}\n");

        let owned = if borrows {
            format!("{}<'static>", rust_name)
        } else {
            rust_name.clone()
        };
        let _ = writeln!(
            out,
            "impl<'a> bruce_graphql::record::Record<'a> for {}{} {{",
            rust_name, lifetime
        );
        let _ = writeln!(out, "    type Owned = {};", owned);
        let _ = writeln!(out, "    const NAME: &'static str = \"{}\";\n", object.name);
        let _ = writeln!(out, "    fn into_owned(self) -> {} {{", owned);
        if borrows {
            let _ = writeln!(out, "        {} {{", rust_name);
            for field in &object.fields {
                let rust_field = field_name(&field.name);
                let expr = format!("self.{}", rust_field);
                let _ = writeln!(
                    out,
                    "            {}: {},",
                    rust_field,
                    self.owned(&object.name, &expr, &field.field_type, true)
                );
            }
            let _ = writeln!(out, "        }}");
        } else {
            let _ = writeln!(out, "        self");
        }
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}\n");
    }

    /// Writes the parts both kinds of enum share: the type, `ALL`, `name`, `VALUES` and the `RecordEnum` impl. `ids` is
    /// given for an enum of Bruce IDs, whose `_ID` constants `VALUES` refers to.
    fn generate_enum_common(
        &self,
        out: &mut String,
        enum_type: &EnumType<'_, String>,
        derives: &str,
        ids: Option<&[BruceIdText]>,
    ) {
        let rust_name = to_pascal_case(&enum_type.name);
        let default_doc = format!("The `{}` enum of {}.", enum_type.name, self.file_name);
        write_doc(out, "", enum_type.description.as_deref().unwrap_or(&default_doc), None);
        let _ = writeln!(
            out,
            "#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash{})]",
            derives
        );
        if !derives.is_empty() {
            let _ = writeln!(out, "#[serde(crate = \"bruce_graphql::serde\")]");
        }
        let _ = writeln!(out, "pub enum {} {{", rust_name);
        for value in &enum_type.values {
            let default_doc = format!("The `{}` value.", value.name);
            write_doc(
                out,
                "    ",
                value.description.as_deref().unwrap_or(&default_doc),
                deprecation(&value.directives),
            );
            if !derives.is_empty() {
                let _ = writeln!(out, "    #[serde(rename = \"{}\")]", value.name);
            }
            let _ = writeln!(out, "    {},", to_pascal_case(&value.name));
        }
        let _ = writeln!(out, "}}\n");

        let _ = writeln!(out, "impl {} {{", rust_name);
        let _ = writeln!(
            out,
            "    /// Every value, in the schema's order, e.g. to match on; `VALUES` holds each with its details."
        );
        let _ = writeln!(
            out,
            "    pub const ALL: [{}; {}] = [",
            rust_name,
            enum_type.values.len()
        );
        for value in &enum_type.values {
            let _ = writeln!(out, "        {}::{},", rust_name, to_pascal_case(&value.name));
        }
        let _ = writeln!(out, "    ];\n");
        let _ = writeln!(out, "    /// The value's name in the schema.");
        let _ = writeln!(out, "    pub const fn name(self) -> &'static str {{");
        let _ = writeln!(out, "        match self {{");
        for value in &enum_type.values {
            let _ = writeln!(
                out,
                "            {}::{} => \"{}\",",
                rust_name,
                to_pascal_case(&value.name),
                value.name
            );
        }
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out, "    }}\n");

        // Descriptions as Rust string literals: `{:?}` escapes quotes, backslashes and new lines as Rust does.
        let literal = |text: &Option<String>| match text {
            Some(text) => format!("Some({:?})", text.trim()),
            None => "None".to_string(),
        };
        let _ = writeln!(
            out,
            "    /// Every value with its name, description and the text it is written as in JSON, in the same"
        );
        let _ = writeln!(out, "    /// order as `ALL`, e.g. for a user interface to offer them from.");
        let _ = writeln!(
            out,
            "    pub const VALUES: [bruce_graphql::record::EnumValue<{}>; {}] = [",
            rust_name,
            enum_type.values.len()
        );
        for (i, value) in enum_type.values.iter().enumerate() {
            // The text the value is written as in JSON: its ID's Canonical form for an enum of Bruce IDs, otherwise
            // its name.
            let serialized = match ids {
                Some(ids) => &ids[i].canonical,
                None => &value.name,
            };
            let _ = writeln!(out, "        bruce_graphql::record::EnumValue {{");
            let _ = writeln!(
                out,
                "            value: {}::{},",
                rust_name,
                to_pascal_case(&value.name)
            );
            let _ = writeln!(out, "            name: \"{}\",", value.name);
            let _ = writeln!(out, "            description: {},", literal(&value.description));
            let _ = writeln!(out, "            serialized: {:?},", serialized);
            let _ = writeln!(out, "        }},");
        }
        let _ = writeln!(out, "    ];");
        let _ = writeln!(out, "}}\n");

        let _ = writeln!(out, "impl bruce_graphql::record::RecordEnum for {} {{", rust_name);
        let _ = writeln!(out, "    const NAME: &'static str = \"{}\";", enum_type.name);
        let _ = writeln!(
            out,
            "    const DESCRIPTION: Option<&'static str> = {};",
            literal(&enum_type.description)
        );
        let _ = writeln!(
            out,
            "    const VALUES: &'static [bruce_graphql::record::EnumValue<Self>] = &{}::VALUES;",
            rust_name
        );
        let _ = writeln!(out, "}}\n");
    }

    /// Writes an enum which serializes as its values' names.
    fn generate_enum(&self, out: &mut String, enum_type: &EnumType<'_, String>) {
        self.generate_enum_common(
            out,
            enum_type,
            ", bruce_graphql::serde::Serialize, bruce_graphql::serde::Deserialize",
            None,
        );
    }

    /// Writes an enum of Bruce IDs, which serializes as the chosen value's ID in its Canonical form and reads any.
    fn generate_bruce_id_enum(&self, out: &mut String, enum_type: &EnumType<'_, String>, ids: &[BruceIdText]) {
        const BRUCE_ID: &str = "bruce_graphql::bruce_id::BruceId";
        let rust_name = to_pascal_case(&enum_type.name);
        self.generate_enum_common(out, enum_type, "", Some(ids));
        let constant = |name: &str| format!("{}_ID", to_constant_case(name));

        let _ = writeln!(out, "impl {} {{", rust_name);
        for (value, id) in enum_type.values.iter().zip(ids) {
            let _ = writeln!(
                out,
                "    /// The Bruce ID of `{}`, `{}` in the schema.",
                value.name, id.schema
            );
            let _ = writeln!(
                out,
                "    pub const {}: {} = {}::from_literal({:?});\n",
                constant(&value.name),
                BRUCE_ID,
                BRUCE_ID,
                id.canonical
            );
        }
        let _ = writeln!(out, "    /// The value's Bruce ID.");
        let _ = writeln!(out, "    pub const fn bruce_id(self) -> {} {{", BRUCE_ID);
        let _ = writeln!(out, "        match self {{");
        for value in &enum_type.values {
            let _ = writeln!(
                out,
                "            {}::{} => Self::{},",
                rust_name,
                to_pascal_case(&value.name),
                constant(&value.name)
            );
        }
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out, "    }}\n");
        let _ = writeln!(out, "    /// The value with this Bruce ID, if there is one.");
        let _ = writeln!(out, "    pub fn from_bruce_id(id: &{}) -> Option<Self> {{", BRUCE_ID);
        let _ = writeln!(
            out,
            "        Self::ALL.into_iter().find(|value| value.bruce_id() == *id)"
        );
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}\n");

        let _ = writeln!(
            out,
            "// Evaluates every ID at compile time, so that one mistyped in the schema stops the build."
        );
        let _ = writeln!(out, "const _: () = {{");
        for value in &enum_type.values {
            let _ = writeln!(out, "    let _ = {}::{};", rust_name, constant(&value.name));
        }
        let _ = writeln!(out, "}};\n");

        let _ = writeln!(out, "impl bruce_graphql::serde::Serialize for {} {{", rust_name);
        let _ = writeln!(
            out,
            "    fn serialize<S: bruce_graphql::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {{"
        );
        // The value's `serialized` text, so that JSON holds exactly what `VALUES` says it does.
        let _ = writeln!(out, "        serializer.serialize_str(match self {{");
        for (value, id) in enum_type.values.iter().zip(ids) {
            let _ = writeln!(
                out,
                "            {}::{} => {:?},",
                rust_name,
                to_pascal_case(&value.name),
                id.canonical
            );
        }
        let _ = writeln!(out, "        }})");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}\n");
        let _ = writeln!(
            out,
            "impl<'de> bruce_graphql::serde::Deserialize<'de> for {} {{",
            rust_name
        );
        let _ = writeln!(out, "    fn deserialize<D: bruce_graphql::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {{");
        let _ = writeln!(
            out,
            "        let id = <{} as bruce_graphql::serde::Deserialize>::deserialize(deserializer)?;",
            BRUCE_ID
        );
        let _ = writeln!(out, "        Self::from_bruce_id(&id).ok_or_else(|| {{");
        let _ = writeln!(
            out,
            "            <D::Error as bruce_graphql::serde::de::Error>::custom(format!(\"{{}} is not a {}\", id))",
            enum_type.name
        );
        let _ = writeln!(out, "        }})");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}\n");
    }
}

/// The name a type refers to, beneath its lists and non-null markers.
fn base_name<'t>(field_type: &'t Type<'_, String>) -> &'t str {
    match field_type {
        Type::NamedType(name) => name,
        Type::ListType(inner) | Type::NonNullType(inner) => base_name(inner),
    }
}

/// The record type a field holds directly, not in a list, if it holds one.
fn direct_object<'k>(kinds: &'k HashMap<String, Kind>, field_type: &Type<'_, String>) -> Option<&'k str> {
    match field_type {
        Type::NamedType(name) => match kinds.get(name) {
            Some(Kind::Object(object)) => Some(object),
            _ => None,
        },
        Type::NonNullType(inner) => direct_object(kinds, inner),
        Type::ListType(_) => None,
    }
}

/// A field's Rust name: snake case, made raw if it is a keyword, or given a trailing `_` if it cannot be raw.
fn field_name(name: &str) -> String {
    let snake = to_snake_case(name);
    match snake.as_str() {
        "self" | "Self" | "super" | "crate" => format!("{}_", snake),
        s if KEYWORDS.contains(&s) => format!("r#{}", snake),
        _ => snake,
    }
}

/// A Bruce ID as the schema spells it and in the Canonical form, which is how it is written in JSON.
struct BruceIdText {
    schema: String,
    canonical: String,
}

/// The Canonical form of a Bruce ID written in the Canonical or Short form, or `None` for the Base64 form.
///
/// These are the first steps of bruce-id.md's parser, Section 3.4: hyphens removed, case folded, a Short form padded on
/// the left to 27 characters. For a valid ID what remains is exactly its Canonical form, since each character maps to
/// one value and back; whether it is valid is checked when the generated code compiles, by `BruceId::from_literal`.
/// The Base64 form would need decoding, which the builder does not do.
fn canonical_text(id: &str) -> Option<String> {
    if id.starts_with(['E', 'I', 'O', 'U']) {
        return None;
    }
    let folded: String = id
        .chars()
        .filter(|c| *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    Some(format!("{:0>27}", folded))
}

/// Refuses any directive other than those allowed in its place, so that a mistyped one is not silently ignored.
fn check_directives(
    errors: &mut Vec<String>,
    at: &dyn Fn(&Pos, String) -> String,
    pos: &Pos,
    directives: &[graphql_parser::schema::Directive<'_, String>],
    allowed: &[&str],
) {
    for directive in directives {
        if !allowed.contains(&directive.name.as_str()) {
            errors.push(at(
                pos,
                format!("@{} is not a directive records use here", directive.name),
            ));
        }
    }
}

/// The reason given by an `@deprecated` directive, or a default, if there is one.
fn deprecation(directives: &[graphql_parser::schema::Directive<'_, String>]) -> Option<String> {
    let directive = directives.iter().find(|d| d.name == "deprecated")?;
    let reason = directive.arguments.iter().find_map(|(name, value)| match value {
        Value::String(reason) if name == "reason" => Some(reason.clone()),
        _ => None,
    });
    Some(reason.unwrap_or_else(|| "No longer supported.".to_string()))
}

/// Writes a doc comment, with a deprecation note after it.
fn write_doc(out: &mut String, indent: &str, text: &str, deprecated: Option<String>) {
    for line in text.trim().lines() {
        let _ = writeln!(out, "{}/// {}", indent, line.trim_end());
    }
    if let Some(reason) = deprecated {
        let _ = writeln!(out, "{}///\n{}/// Deprecated: {}", indent, indent, reason);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generate(schema: &str) -> Result<String, Vec<String>> {
        records("test").generate(schema, "test.graphql")
    }

    #[test]
    fn unsupported_definitions_and_unknown_types_are_refused() {
        let errors = generate(
            r#"
            interface Named { name: String! }
            union Either = A | B
            input Filter { name: String }
            scalar Money
            type A { b: Missing!, c(x: Int): Int }
            "#,
        )
        .unwrap_err();
        let all = errors.join("\n");
        assert!(all.contains("an interface is not supported"), "{all}");
        assert!(all.contains("a union is not supported"), "{all}");
        assert!(all.contains("an input type is not supported"), "{all}");
        assert!(all.contains("scalar Money has no Rust type"), "{all}");
        assert!(all.contains("A.b has the unknown type Missing"), "{all}");
        assert!(all.contains("A.c takes arguments"), "{all}");
    }

    #[test]
    fn bruce_id_enums_need_an_id_on_every_value_and_no_repeats() {
        let errors = generate(
            r#"
            enum Half { A @bruce_id(id: "1-000-001"), B }
            enum Repeated { A @bruce_id(id: "1-000-001"), B @bruce_id(id: "1000001") }
            enum Misspelt { A @bruce_ids(id: "1-000-001") }
            enum Base64 { A @bruce_id(id: "E-------------2wIV---1c") }
            "#,
        )
        .unwrap_err();
        let all = errors.join("\n");
        assert!(all.contains("either every value of Half has @bruce_id"), "{all}");
        assert!(all.contains("Repeated.B has the same Bruce ID as A"), "{all}");
        assert!(all.contains("@bruce_ids is not a directive records use here"), "{all}");
        assert!(
            all.contains("Base64.A: write the Bruce ID in the Canonical or Short form"),
            "{all}"
        );
    }

    #[test]
    fn short_and_canonical_spellings_become_the_canonical_form() {
        assert_eq!(canonical_text("Z-000-000-001").unwrap(), "00000000000000000Z000000001");
        assert_eq!(canonical_text("z000000001").unwrap(), "00000000000000000Z000000001");
        assert_eq!(canonical_text("0").unwrap(), "000000000000000000000000000");
        let type2 = "20000000000000000ZJ700000588000001NJ2V0D";
        assert_eq!(canonical_text(type2).unwrap(), type2);
        assert_eq!(canonical_text("I2-------------2wIV---1c7----0f3LkC"), None);
    }

    #[test]
    fn self_reference_is_boxed_and_lists_are_not() {
        let code = generate("type Node { name: String!, parent: Node, children: [Node!]! }").unwrap();
        assert!(code.contains("pub parent: Option<Box<Node<'a>>>,"), "{code}");
        assert!(code.contains("pub children: Vec<Node<'a>>,"), "{code}");
    }

    #[test]
    fn a_record_with_no_strings_has_no_lifetime() {
        let code = generate("scalar Int64\ntype Count { value: Int64!, flag: Boolean }").unwrap();
        assert!(code.contains("pub struct Count {"), "{code}");
        assert!(code.contains("pub value: bruce_graphql::types::Int64,"), "{code}");
    }

    #[test]
    fn keywords_are_raw_and_other_names_are_renamed() {
        let code = generate("type T { type: String!, createdAt: Int!, self: Int! }").unwrap();
        assert!(code.contains("pub r#type: bruce_graphql::record::Str<'a>,"), "{code}");
        assert!(
            code.contains("#[serde(rename = \"createdAt\")]\n    pub created_at: i32,"),
            "{code}"
        );
        assert!(
            code.contains("#[serde(rename = \"self\")]\n    pub self_: i32,"),
            "{code}"
        );
    }
}
