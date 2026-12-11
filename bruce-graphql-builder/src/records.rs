//! The records generator, `Builder::with_records`: a Rust type for every type in a GraphQL schema, with no queries.
//!
//! A query's types are shaped by its selection; a record's are the schema's types themselves, for JSON documents an
//! application stores, signs and exchanges, such as bruce-db's. The two are generated separately, so that neither
//! changes the other's code: this builder works from `graphql_parser`'s schema syntax tree, which keeps the directives
//! records use, and shares nothing with the query builder but the naming helpers.
//!
//! A schema for records holds `type`, `interface` and `enum` definitions and `scalar` declarations only. Each `type`
//! becomes a struct whose strings refer to the text it was read from, with no lifetime (see `bruce_graphql::record`);
//! each `enum` a Rust enum; each scalar the Rust type given for it with `with_type`, or one of the defaults below. An
//! enum whose every value carries a directive registered with `Builder::with_literal`, e.g. `@bruce_id(id: "...")`, is
//! an enum of that directive's Rust type, written in JSON as the text the registered check gives for the value.
//!
//! Each `interface` becomes a Rust enum with a variant for each type which implements it, told apart in JSON by
//! `__typename`, as GraphQL tells them apart. A type which implements an interface writes its `__typename` first and
//! checks it when read, so that a record of another type is refused as such. As GraphQL requires, the type lists
//! every field of the interface, with the same types; a type implements at most one interface. An interface marked
//! `@bruce_allow_unknown_variants(variant: "...", typename: "...", json: "...")` reads a record of a type the schema
//! does not define as the type `variant` names, holding its typename, the interface's fields and its JSON in fields
//! the developer names too, rather than refusing it.
//!
//! A field marked `@bruce_key`, e.g. `objectId: BruceId! @bruce_key`, is one of its type's keys, which a store finds the
//! record by; a type with a key can be stored. A field with `@bruce_link(key: "objectId")` links to another record
//! rather than holding it: it holds the value of the named key of the record it links to, and the builder sets it from
//! a record. Links may form loops, which records held within each other may not.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use graphql_parser::schema::{
    parse_schema, Definition, EnumType, Field, InterfaceType, ObjectType, Type, TypeDefinition, Value,
};
use graphql_parser::Pos;
use indexmap::IndexMap;
use inflections::case::{to_constant_case, to_snake_case};

use crate::utils::to_pascal_case;

/// The scalars every schema for records may declare without `with_type`, and the runtime types they become.
const DEFAULT_SCALARS: [(&str, &str); 3] = [
    ("Int64", "bruce_graphql::types::Int64"),
    ("UInt64", "bruce_graphql::types::UInt64"),
    ("Timestamp", "bruce_graphql::types::Timestamp"),
];

/// A directive which gives each value of an enum a literal of a Rust type, registered with `Builder::with_literal`,
/// e.g. `@bruce_id(id: "Z-000-000-001")`, so that the enum is written in JSON as the chosen value's literal.
///
/// The type is outside bruce-graphql, which knows nothing of it but what is registered here: the check, called when
/// the code is generated, and, by convention, the type's `const fn from_literal(&str) -> Self`, which the generated
/// constants call with the text the check gave. The type also implements `Deserialize`, `PartialEq` and `Display`.
pub(crate) struct Literal {
    /// The directive's name, e.g. `bruce_id`.
    pub(crate) directive: String,
    /// The directive's one argument, a string, e.g. `id`.
    pub(crate) argument: String,
    /// The Rust type, by its full path, e.g. `bruce_id::BruceId`.
    pub(crate) rust_type: String,
    /// Checks a literal as the schema spells it, giving the exact text it is written as in JSON, or why it is invalid.
    pub(crate) check: Box<LiteralCheck>,
}

/// Checks a literal as the schema spells it, giving the exact text it is written as in JSON, or why it is invalid.
pub(crate) type LiteralCheck = dyn Fn(&str) -> Result<String, String>;

/// The directive which makes a field a link to another record, stored as the value of one of that record's fields,
/// its key, e.g. `sponsor: PrincipalRecord @bruce_link(key: "objectId")`.
const LINK_DIRECTIVE: &str = "bruce_link";

/// The directive which makes a field one of its record type's keys, e.g. `objectId: BruceId! @bruce_key`: a store
/// finds the record by it, and links name it. A type with a key can be stored.
const KEY_DIRECTIVE: &str = "bruce_key";

/// The directive which lets an interface hold records of types its schema does not define, e.g. `interface Binding
/// @bruce_allow_unknown_variants(variant: "UnknownBinding", typename: "type_name", json: "source")`: such a record is
/// read as the type `variant` names, its typename and its JSON in the fields `typename` and `json` name, rather than
/// refused. Every name is the developer's; the generator makes none up.
const OPEN_DIRECTIVE: &str = "bruce_allow_unknown_variants";

/// The arguments of `@bruce_allow_unknown_variants`, each naming something the generator would otherwise have to.
const OPEN_ARGUMENTS: [&str; 3] = ["variant", "typename", "json"];

/// The names an interface's `@bruce_allow_unknown_variants` gives: the type, and variant, for records of types the
/// schema does not define, and that type's fields for the record's typename and for its JSON.
struct OpenNames<'i> {
    variant: &'i str,
    typename: &'i str,
    json: &'i str,
}

/// The JSON field which names the type of a record which implements an interface, as GraphQL names it.
const TYPENAME_FIELD: &str = "__typename";

/// The Rust type of a schema `String` or `ID` field.
const STR_TYPE: &str = "String";

/// The names of methods every record type or its builder has, which a field's name would clash with.
const RESERVED: [&str; 6] = ["builder", "to_builder", "into_builder", "store", "build", "build_at"];

/// Rust's keywords, which a field name must not be as it stands.
const KEYWORDS: [&str; 52] = [
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn",
    "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self",
    "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "abstract", "become",
    "box", "do", "final", "macro", "override", "priv", "try", "typeof", "unsized", "virtual", "yield", "gen",
];

/// Generates the module `module_name`, holding a Rust type for every type, interface and enum in a schema, from the
/// schema's text, or lists every error in it. `types` maps scalars to Rust types, over the defaults above.
///
/// A schema with errors gives a module holding a `compile_error!` which lists them, so that the build stops where the
/// IDE shows it; each error is also given to Cargo as a warning.
pub(crate) fn generate(
    schema: &str,
    file_name: &str,
    types: &IndexMap<String, String>,
    literals: &[Literal],
    module_name: &str,
) -> String {
    let mut all_types: IndexMap<String, String> = DEFAULT_SCALARS
        .iter()
        .map(|(name, rust)| (name.to_string(), rust.to_string()))
        .collect();
    all_types.extend(types.iter().map(|(name, rust)| (name.clone(), rust.clone())));
    match try_generate(schema, file_name, &all_types, literals, module_name) {
        Ok(code) => code,
        Err(errors) => {
            for error in &errors {
                println!("cargo::warning={}", error);
            }
            let message = errors.join("\n").replace('\\', "\\\\").replace('"', "\\\"");
            format!(
                "pub mod {} {{\ncompile_error!(\"Errors in the schema, for its records:\\n{}\");\n}}\n",
                to_snake_case(module_name),
                message
            )
        }
    }
}

/// Generates the module, or lists every error in the schema.
fn try_generate(
    schema: &str,
    file_name: &str,
    types: &IndexMap<String, String>,
    literals: &[Literal],
    module_name: &str,
) -> Result<String, Vec<String>> {
    let document = parse_schema::<String>(schema).map_err(|error| vec![format!("{}: {}", file_name, error)])?;
    let model = Model::new(&document.definitions, types, literals, file_name)?;
    model
        .generate(module_name, file_name)
        .map_err(|error| vec![format!("{}: {}", file_name, error)])
}

/// What a named type in the schema becomes.
#[derive(Clone)]
enum Kind {
    /// A string.
    Str,
    /// A type which owns its data: a built-in number or Boolean, a mapped scalar, or an enum.
    Plain(String),
    /// A record type, by its schema name.
    Object(String),
    /// An interface, by its schema name: an enum of the record types which implement it.
    Interface(String),
}

/// The checked contents of a schema for records.
struct Model<'d> {
    file_name: String,
    kinds: HashMap<String, Kind>,
    objects: Vec<&'d ObjectType<'d, String>>,
    enums: Vec<&'d EnumType<'d, String>>,
    interfaces: Vec<&'d InterfaceType<'d, String>>,
    /// The enums whose values are literals of a registered type, by the enum's name.
    literal_enums: HashMap<String, LiteralEnum>,
}

impl<'d> Model<'d> {
    fn new(
        definitions: &'d [Definition<'d, String>],
        types: &IndexMap<String, String>,
        literals: &[Literal],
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
        let mut interfaces = Vec::new();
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
                Definition::TypeDefinition(TypeDefinition::Interface(interface)) => {
                    interfaces.push(interface);
                    (
                        &interface.position,
                        &interface.name,
                        Kind::Interface(interface.name.clone()),
                    )
                }
                Definition::TypeDefinition(other) => {
                    let (pos, what) = match other {
                        TypeDefinition::Union(t) => (&t.position, "a union"),
                        TypeDefinition::InputObject(t) => (&t.position, "an input type"),
                        _ => unreachable!("scalars, objects, enums and interfaces are matched above"),
                    };
                    errors.push(at(pos, format!("{} is not supported in a schema for records", what)));
                    continue;
                }
                Definition::SchemaDefinition(schema) => {
                    errors.push(at(
                        &schema.position,
                        "a schema for records has no schema definition".to_string(),
                    ));
                    continue;
                }
                Definition::TypeExtension(_) => {
                    errors.push(format!(
                        "{}: type extensions are not supported in a schema for records",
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
            interfaces,
            literal_enums: HashMap::new(),
        };
        model.check_objects(&mut errors, &at);
        model.check_interfaces(&mut errors, &at);
        model.check_cycles(&mut errors, &at);
        model.check_enums(&mut errors, &at, literals);
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(model)
    }

    /// Checks each record type's fields: their types are defined, they take no arguments, and their Rust names are
    /// distinct; and a type which implements an interface implements one, with every field of it, of the same type.
    fn check_objects(&self, errors: &mut Vec<String>, at: &dyn Fn(&Pos, String) -> String) {
        for object in &self.objects {
            match object.implements_interfaces.as_slice() {
                [] => {}
                [name] => match self.interfaces.iter().find(|interface| &interface.name == name) {
                    None => errors.push(at(
                        &object.position,
                        format!(
                            "{} implements {}, which is not an interface in the schema",
                            object.name, name
                        ),
                    )),
                    Some(interface) => {
                        for field in &interface.fields {
                            match object.fields.iter().find(|own| own.name == field.name) {
                                None => errors.push(at(
                                    &object.position,
                                    format!(
                                        "{} implements {} but has no field {}: a type lists every field of its \
                                         interface",
                                        object.name, name, field.name
                                    ),
                                )),
                                Some(own) if own.field_type != field.field_type => errors.push(at(
                                    &own.position,
                                    format!(
                                        "{}.{} is {}, but {}.{} is {}: a type's fields have its interface's types \
                                         exactly",
                                        object.name, own.name, own.field_type, name, field.name, field.field_type
                                    ),
                                )),
                                Some(own) if is_key(own) != is_key(field) => errors.push(at(
                                    &own.position,
                                    format!(
                                        "{}.{} must be marked @{} exactly as {}.{} is",
                                        object.name, own.name, KEY_DIRECTIVE, name, field.name
                                    ),
                                )),
                                Some(own) if link_key(own) != link_key(field) => errors.push(at(
                                    &own.position,
                                    format!(
                                        "{}.{} must link as {}.{} does, with the same key",
                                        object.name, own.name, name, field.name
                                    ),
                                )),
                                Some(_) => {}
                            }
                        }
                    }
                },
                _ => errors.push(at(
                    &object.position,
                    format!(
                        "{} implements more than one interface, which records do not",
                        object.name
                    ),
                )),
            }
            check_directives(errors, at, &object.position, &object.directives, &[]);
            self.check_fields(errors, at, &object.name, &object.fields);
        }
    }

    /// Checks the fields of a record type or an interface: their types are defined, they take no arguments, and their
    /// Rust names are distinct.
    fn check_fields(
        &self,
        errors: &mut Vec<String>,
        at: &dyn Fn(&Pos, String) -> String,
        owner: &str,
        fields: &[Field<'_, String>],
    ) {
        let mut rust_names = HashSet::new();
        for field in fields {
            if !field.arguments.is_empty() {
                errors.push(at(&field.position, format!("{}.{} takes arguments", owner, field.name)));
            }
            check_directives(
                errors,
                at,
                &field.position,
                &field.directives,
                &["deprecated", LINK_DIRECTIVE, KEY_DIRECTIVE],
            );
            self.check_link(errors, at, owner, field);
            self.check_key(errors, at, owner, field);
            let name = base_name(&field.field_type);
            if !self.kinds.contains_key(name) {
                errors.push(at(
                    &field.position,
                    format!("{}.{} has the unknown type {}", owner, field.name, name),
                ));
            }
            if RESERVED.contains(&setter_name(&field.name).as_str()) {
                errors.push(at(
                    &field.position,
                    format!(
                        "{}.{}: a field cannot be called {}, which records use as a method's name",
                        owner, field.name, field.name
                    ),
                ));
            }
            if !rust_names.insert(field_name(&field.name)) {
                errors.push(at(
                    &field.position,
                    format!("{}.{} has the same Rust name as another field", owner, field.name),
                ));
            }
        }
    }

    /// Checks a link field: `@bruce_link` names one key, a field marked `@bruce_key` of the record type or interface
    /// the field links to; and the link is to one record or a list of them.
    fn check_link(
        &self,
        errors: &mut Vec<String>,
        at: &dyn Fn(&Pos, String) -> String,
        owner: &str,
        field: &Field<'_, String>,
    ) {
        let Some(directive) = field.directives.iter().find(|d| d.name == LINK_DIRECTIVE) else {
            return;
        };
        let here = format!("{}.{}", owner, field.name);
        let Some(key) = link_key(field) else {
            errors.push(at(
                &directive.position,
                format!("@{} takes one argument, key, a string", LINK_DIRECTIVE),
            ));
            return;
        };
        if list_depth(&field.field_type) > 1 {
            errors.push(at(
                &field.position,
                format!("{} is a list of lists, which cannot be a link", here),
            ));
        }
        let target = base_name(&field.field_type);
        if !matches!(self.kinds.get(target), Some(Kind::Object(_) | Kind::Interface(_))) {
            errors.push(at(
                &field.position,
                format!("{} links to {}, which is not a record type or interface", here, target),
            ));
            return;
        }
        let Some(key_field) = self.fields_of(target).iter().find(|f| f.name == key) else {
            errors.push(at(
                &directive.position,
                format!("{} links by {}, which {} does not have", here, key, target),
            ));
            return;
        };
        if !is_key(key_field) {
            errors.push(at(
                &directive.position,
                format!(
                    "{} links by {}.{}, which is not a key of {}: mark it @{}",
                    here, target, key, target, KEY_DIRECTIVE
                ),
            ));
        }
    }

    /// Checks a key field: `@bruce_key` takes no arguments, and the field holds a non-null scalar, string or enum,
    /// and is not a link.
    fn check_key(
        &self,
        errors: &mut Vec<String>,
        at: &dyn Fn(&Pos, String) -> String,
        owner: &str,
        field: &Field<'_, String>,
    ) {
        let Some(directive) = field.directives.iter().find(|d| d.name == KEY_DIRECTIVE) else {
            return;
        };
        if !directive.arguments.is_empty() {
            errors.push(at(
                &directive.position,
                format!("@{} takes no arguments", KEY_DIRECTIVE),
            ));
        }
        let usable = match &field.field_type {
            Type::NonNullType(inner) => match inner.as_ref() {
                Type::NamedType(name) => matches!(self.kinds.get(name), Some(Kind::Str | Kind::Plain(_))),
                _ => false,
            },
            _ => false,
        };
        if !usable || link_key(field).is_some() {
            errors.push(at(
                &field.position,
                format!(
                    "{}.{} cannot be a key: a key is a non-null scalar, string or enum, and not a link",
                    owner, field.name
                ),
            ));
        }
    }

    /// The fields of a record type or interface, by its name.
    fn fields_of(&self, name: &str) -> &'d [Field<'d, String>] {
        if let Some(object) = self.objects.iter().find(|object| object.name == name) {
            return &object.fields;
        }
        match self.interfaces.iter().find(|interface| interface.name == name) {
            Some(interface) => &interface.fields,
            None => &[],
        }
    }

    /// The Rust type of a link field's key, if the field is a link.
    fn link_key_type(&self, field: &Field<'_, String>) -> Option<String> {
        let key = link_key(field)?;
        let key_field = self
            .fields_of(base_name(&field.field_type))
            .iter()
            .find(|f| f.name == key)?;
        Some(self.rust_inner(&key_field.field_type))
    }

    /// The Rust type of a field: a link's is its key's.
    fn field_rust_type(&self, field: &Field<'_, String>) -> String {
        self.rust_type_as(&field.field_type, self.link_key_type(field).as_deref())
    }

    /// Checks each interface: it implements none, has no directives, its fields are sound and not called `typename`,
    /// which its enum uses, and at least one type implements it.
    fn check_interfaces(&self, errors: &mut Vec<String>, at: &dyn Fn(&Pos, String) -> String) {
        for interface in &self.interfaces {
            if !interface.implements_interfaces.is_empty() {
                errors.push(at(
                    &interface.position,
                    format!(
                        "{} implements an interface, which interfaces do not, in a schema for records",
                        interface.name
                    ),
                ));
            }
            check_directives(
                errors,
                at,
                &interface.position,
                &interface.directives,
                &[OPEN_DIRECTIVE],
            );
            self.check_fields(errors, at, &interface.name, &interface.fields);
            self.check_open(errors, at, interface);
            for field in &interface.fields {
                if field_name(&field.name) == "typename" {
                    errors.push(at(
                        &field.position,
                        format!(
                            "{}.{}: an interface's field cannot be called typename, which its enum uses",
                            interface.name, field.name
                        ),
                    ));
                }
            }
            if self.implementors(&interface.name).is_empty() {
                errors.push(at(
                    &interface.position,
                    format!("no type implements {}", interface.name),
                ));
            }
        }
    }

    /// Checks an interface's `@bruce_allow_unknown_variants`: its `variant` is a Rust type name not used by anything
    /// in the schema; its `typename` and `json` are Rust field names, different from each other and from the
    /// interface's fields; and the interface cannot be stored, since a record of an unknown type has no keys the store
    /// knows.
    fn check_open(
        &self,
        errors: &mut Vec<String>,
        at: &dyn Fn(&Pos, String) -> String,
        interface: &InterfaceType<'_, String>,
    ) {
        let Some(directive) = interface.directives.iter().find(|d| d.name == OPEN_DIRECTIVE) else {
            return;
        };
        let Some(names) = open_names(interface) else {
            errors.push(at(
                &directive.position,
                format!(
                    "@{} takes three arguments, {}, each a string naming what it holds",
                    OPEN_DIRECTIVE,
                    OPEN_ARGUMENTS.join(", ")
                ),
            ));
            return;
        };
        let mut characters = names.variant.chars();
        let is_type_name =
            characters.next().is_some_and(|c| c.is_ascii_uppercase()) && characters.all(|c| c.is_ascii_alphanumeric());
        if !is_type_name {
            errors.push(at(
                &directive.position,
                format!(
                    "{}'s variant {:?} is not a Rust type name, a capital then letters and digits",
                    interface.name, names.variant
                ),
            ));
        }
        if self
            .kinds
            .keys()
            .any(|name| name == names.variant || to_pascal_case(name) == names.variant)
        {
            errors.push(at(
                &directive.position,
                format!(
                    "{}'s variant {} is a name the schema already uses",
                    interface.name, names.variant
                ),
            ));
        }
        for (argument, field) in [("typename", names.typename), ("json", names.json)] {
            let mut characters = field.chars();
            let is_field_name = characters.next().is_some_and(|c| c.is_ascii_lowercase())
                && characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                && !KEYWORDS.contains(&field);
            if !is_field_name {
                errors.push(at(
                    &directive.position,
                    format!(
                        "{}'s {} {:?} is not a Rust field name, lower case letters, digits and _, and not a keyword",
                        interface.name, argument, field
                    ),
                ));
            }
            if interface
                .fields
                .iter()
                .any(|f| field_name(&f.name) == field || self.getter(f, "self").0 == field)
            {
                errors.push(at(
                    &directive.position,
                    format!(
                        "{}'s {} {} is the name of one of its fields",
                        interface.name, argument, field
                    ),
                ));
            }
        }
        if names.typename == names.json {
            errors.push(at(
                &directive.position,
                format!(
                    "{}'s typename and json are both {}, which must differ",
                    interface.name, names.json
                ),
            ));
        }
        if self.interface_storable(interface) {
            errors.push(at(
                &directive.position,
                format!(
                    "{} allows unknown variants and can be stored, which records do not support: a record of an unknown \
                     type has no keys",
                    interface.name
                ),
            ));
        }
    }

    /// The record types which implement an interface, in the schema's order.
    fn implementors(&self, interface: &str) -> Vec<&'d ObjectType<'d, String>> {
        self.objects
            .iter()
            .copied()
            .filter(|object| object.implements_interfaces.iter().any(|name| name == interface))
            .collect()
    }

    /// The interface a record type implements, if it implements one.
    fn interface_of(&self, object: &ObjectType<'_, String>) -> Option<&'d InterfaceType<'d, String>> {
        let name = object.implements_interfaces.first()?;
        self.interfaces
            .iter()
            .copied()
            .find(|interface| &interface.name == name)
    }

    /// Checks each enum's values, and records the literals of an enum whose values all have one of a registered kind.
    fn check_enums(&mut self, errors: &mut Vec<String>, at: &dyn Fn(&Pos, String) -> String, literals: &[Literal]) {
        let mut allowed: Vec<&str> = literals.iter().map(|literal| literal.directive.as_str()).collect();
        allowed.push("deprecated");
        for enum_type in &self.enums {
            check_directives(errors, at, &enum_type.position, &enum_type.directives, &[]);
            let mut variants = HashSet::new();
            for value in &enum_type.values {
                check_directives(errors, at, &value.position, &value.directives, &allowed);
                if !variants.insert(to_pascal_case(&value.name)) {
                    errors.push(at(
                        &value.position,
                        format!(
                            "{}.{} has the same Rust name as another value",
                            enum_type.name, value.name
                        ),
                    ));
                }
            }

            // The registered directives this enum's values use: none, or one for every value.
            let used: Vec<&Literal> = literals
                .iter()
                .filter(|literal| {
                    enum_type
                        .values
                        .iter()
                        .any(|value| value.directives.iter().any(|d| d.name == literal.directive))
                })
                .collect();
            let literal = match used.as_slice() {
                [] => continue,
                [literal] => *literal,
                several => {
                    let names: Vec<String> = several
                        .iter()
                        .map(|literal| format!("@{}", literal.directive))
                        .collect();
                    errors.push(at(
                        &enum_type.position,
                        format!(
                            "{} uses {}: an enum's values are all of one kind",
                            enum_type.name,
                            names.join(" and ")
                        ),
                    ));
                    continue;
                }
            };
            if matches!(to_snake_case(&literal.directive).as_str(), "name") {
                errors.push(at(
                    &enum_type.position,
                    format!("@{} would generate a method its enum already has", literal.directive),
                ));
            }
            let mut complete = true;
            let mut seen = HashMap::new();
            let mut texts = Vec::new();
            for value in &enum_type.values {
                let Some(directive) = value.directives.iter().find(|d| d.name == literal.directive) else {
                    complete = false;
                    continue;
                };
                let text = match directive.arguments.as_slice() {
                    [(name, Value::String(text))] if *name == literal.argument => text,
                    _ => {
                        errors.push(at(
                            &directive.position,
                            format!(
                                "@{} takes one argument, {}, a string",
                                literal.directive, literal.argument
                            ),
                        ));
                        continue;
                    }
                };
                match (literal.check)(text) {
                    Ok(serialized) => {
                        if let Some(other) = seen.insert(serialized.clone(), &value.name) {
                            errors.push(at(
                                &value.position,
                                format!(
                                    "{}.{} has the same @{} as {}",
                                    enum_type.name, value.name, literal.directive, other
                                ),
                            ));
                        }
                        texts.push(LiteralText {
                            schema: text.clone(),
                            serialized,
                        });
                    }
                    Err(reason) => errors.push(at(
                        &value.position,
                        format!("{}.{}: {}", enum_type.name, value.name, reason),
                    )),
                }
            }
            if !complete {
                errors.push(at(
                    &enum_type.position,
                    format!(
                        "either every value of {} has @{}, or none does",
                        enum_type.name, literal.directive
                    ),
                ));
            } else if texts.len() == enum_type.values.len() {
                self.literal_enums.insert(
                    enum_type.name.clone(),
                    LiteralEnum {
                        directive: literal.directive.clone(),
                        argument: literal.argument.clone(),
                        rust_type: literal.rust_type.clone(),
                        values: texts,
                    },
                );
            }
        }
    }

    /// Refuses a record type which embeds itself, directly or through other types, in a list or not.
    ///
    /// An embedded record is stored inside its parent, so one which contained itself would be infinitely large, or,
    /// through a list, a tree whose shape the schema does not show. A type which refers to another of its kind links
    /// to it instead, by key, so that loops in the data are followed one step at a time and never stored.
    fn check_cycles(&self, errors: &mut Vec<String>, at: &dyn Fn(&Pos, String) -> String) {
        for object in &self.objects {
            for field in object.fields.iter().filter(|field| link_key(field).is_none()) {
                if let Some(embedded) = embedded_object(&self.kinds, &field.field_type) {
                    if self.reaches(embedded, &object.name) {
                        errors.push(at(
                            &field.position,
                            format!(
                                "{}.{} embeds {}, which contains {} again: an embedded type cannot contain itself, \
                                 directly or through other types; link to it with @{} instead",
                                object.name, field.name, embedded, object.name, LINK_DIRECTIVE
                            ),
                        ));
                    }
                }
            }
        }
    }

    /// Whether `from` reaches `to` through embedded record fields, in lists or not, but not through links.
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
                for field in object.fields.iter().filter(|field| link_key(field).is_none()) {
                    if let Some(next) = embedded_object(&self.kinds, &field.field_type) {
                        stack.push(next.to_string());
                    }
                }
            }
            // An interface holds any of the types which implement it.
            for object in self.implementors(&name) {
                stack.push(object.name.clone());
            }
        }
        false
    }

    /// The Rust type of a type expression without its outer `Option`.
    fn rust_inner(&self, field_type: &Type<'_, String>) -> String {
        self.rust_inner_as(field_type, None)
    }

    /// The Rust type of a type expression, with `base` in place of its named type's if given, as for a link's key.
    fn rust_type_as(&self, field_type: &Type<'_, String>, base: Option<&str>) -> String {
        match field_type {
            Type::NonNullType(inner) => self.rust_inner_as(inner, base),
            other => format!("Option<{}>", self.rust_inner_as(other, base)),
        }
    }

    /// The Rust type of a type expression without its outer `Option`, with `base` in place of its named type's.
    fn rust_inner_as(&self, field_type: &Type<'_, String>, base: Option<&str>) -> String {
        match field_type {
            Type::NamedType(_) if base.is_some() => base.unwrap_or_default().to_string(),
            Type::NamedType(name) => match &self.kinds[name] {
                Kind::Str => STR_TYPE.to_string(),
                Kind::Plain(rust) => rust.clone(),
                Kind::Object(name) => to_pascal_case(name),
                Kind::Interface(name) => to_pascal_case(name),
            },
            Type::ListType(item) => format!("Vec<{}>", self.rust_type_as(item, base)),
            Type::NonNullType(inner) => self.rust_inner_as(inner, base),
        }
    }

    /// Writes the module.
    fn generate(&self, model_name: &str, schema_file_name: &str) -> Result<String, std::fmt::Error> {
        let mut out = String::new();
        writeln!(
            out,
            "// Generated by bruce-graphql-builder's with_records from {}.",
            schema_file_name
        )?;
        writeln!(out, "// Change the schema, not this file.\n")?;
        writeln!(out, "#[allow(unused, clippy::all)]")?;
        writeln!(out, "pub mod {} {{", to_snake_case(model_name))?;
        for object in &self.objects {
            match self.interface_of(object) {
                Some(interface) => self.generate_typed_object(&mut out, object, interface)?,
                None => self.generate_object(&mut out, object)?,
            }
            self.generate_record_methods(&mut out, object)?;
            self.generate_builder(&mut out, object)?;
            self.generate_stored(&mut out, object)?;
        }
        for enum_type in &self.enums {
            match self.literal_enums.get(&enum_type.name) {
                Some(literal) => self.generate_literal_enum(&mut out, enum_type, literal)?,
                None => self.generate_enum(&mut out, enum_type)?,
            }
        }
        for interface in &self.interfaces {
            self.generate_interface(&mut out, interface)?;
            self.generate_stored_interface(&mut out, interface)?;
        }
        writeln!(out, "}} // End of the record module {}", to_snake_case(model_name))?;
        Ok(out)
    }

    fn generate_object(&self, out: &mut String, object: &ObjectType<'_, String>) -> std::fmt::Result {
        let rust_name = to_pascal_case(&object.name);

        let default_doc = format!("The `{}` record type of {}.", object.name, self.file_name);
        write_doc(out, "", object.description.as_deref().unwrap_or(&default_doc), None)?;
        writeln!(
            out,
            "#[derive(Clone, Debug, PartialEq, bruce_graphql::serde::Serialize, bruce_graphql::serde::Deserialize)]"
        )?;
        writeln!(out, "#[serde(crate = \"bruce_graphql::serde\")]")?;
        writeln!(out, "pub struct {} {{", rust_name)?;
        self.write_fields(out, &object.fields, "", true, true)?;
        writeln!(out, "}}\n")?;
        Ok(())
    }

    /// Writes a struct's fields, each with its doc comment if `docs`, its serde attributes if `serde`, and `visibility`.
    fn write_fields(
        &self,
        out: &mut String,
        fields: &[Field<'_, String>],
        visibility: &str,
        docs: bool,
        serde: bool,
    ) -> std::fmt::Result {
        for field in fields {
            if docs {
                let default_doc = format!("The `{}` field.", field.name);
                write_doc(
                    out,
                    "    ",
                    field.description.as_deref().unwrap_or(&default_doc),
                    deprecation(&field.directives),
                )?;
                if let Some(key) = link_key(field) {
                    writeln!(out, "    ///")?;
                    writeln!(
                        out,
                        "    /// A link, holding the `{}` of the [`{}`] it links to.",
                        key,
                        to_pascal_case(base_name(&field.field_type))
                    )?;
                }
            }
            let rust_field = field_name(&field.name);
            if serde {
                if rust_field.trim_start_matches("r#") != field.name {
                    writeln!(out, "    #[serde(rename = \"{}\")]", field.name)?;
                }
                if !matches!(field.field_type, Type::NonNullType(_)) {
                    // A missing field reads as null, and null is left out, so that adding a nullable field to a schema
                    // changes nothing in the records written before it.
                    writeln!(out, "    #[serde(default, skip_serializing_if = \"Option::is_none\")]")?;
                }
            }
            writeln!(
                out,
                "    {}{}: {},",
                visibility,
                rust_field,
                self.field_rust_type(field)
            )?;
        }
        Ok(())
    }

    /// Writes a record type which implements an interface: the struct, and JSON in which its `__typename` comes first
    /// and is checked when read.
    ///
    /// Serde's derives cannot write a field from a constant, so the struct is written through a private shape holding
    /// the typename. It is read by a visitor which checks the typename as soon as it reads it, before the other fields,
    /// so that a record of another type is refused as such rather than for a field it lacks; this is what checks a
    /// stored record's type. The interface's enum reads the typename itself and leaves it out of what it passes on, so
    /// it reads the type through a wrapper which does not require it.
    fn generate_typed_object(
        &self,
        out: &mut String,
        object: &ObjectType<'_, String>,
        interface: &InterfaceType<'_, String>,
    ) -> std::fmt::Result {
        const SERDE: &str = "bruce_graphql::serde";
        let name = to_pascal_case(&object.name);
        let visitor = format!("__{}Visitor", name);
        let untyped = format!("__{}Untyped", name);

        // The struct.
        let default_doc = format!("The `{}` record type of {}.", object.name, self.file_name);
        write_doc(out, "", object.description.as_deref().unwrap_or(&default_doc), None)?;
        writeln!(out, "///")?;
        writeln!(
            out,
            "/// It implements [`{}`]: in JSON its `{}`, `\"{}\"`, comes first, and is checked when it is read.",
            to_pascal_case(&interface.name),
            TYPENAME_FIELD,
            object.name
        )?;
        writeln!(out, "#[derive(Clone, Debug, PartialEq)]")?;
        writeln!(out, "pub struct {} {{", name)?;
        self.write_fields(out, &object.fields, "", true, false)?;
        writeln!(out, "}}\n")?;

        // Writing: the typename from a constant, then the fields, borrowed.
        writeln!(out, "impl {}::Serialize for {} {{", SERDE, name)?;
        writeln!(
            out,
            "    fn serialize<S: {}::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {{",
            SERDE
        )?;
        writeln!(out, "        #[derive({}::Serialize)]", SERDE)?;
        writeln!(out, "        #[serde(crate = \"{}\")]", SERDE)?;
        writeln!(out, "        struct Out<'a> {{")?;
        writeln!(out, "            #[serde(rename = \"{}\")]", TYPENAME_FIELD)?;
        writeln!(out, "            typename: &'static str,")?;
        for field in &object.fields {
            let rust_field = field_name(&field.name);
            if rust_field.trim_start_matches("r#") != field.name {
                writeln!(out, "            #[serde(rename = \"{}\")]", field.name)?;
            }
            match &field.field_type {
                Type::NonNullType(inner) => {
                    writeln!(
                        out,
                        "            {}: &'a {},",
                        rust_field,
                        self.rust_inner_as(inner, self.link_key_type(field).as_deref())
                    )?;
                }
                nullable => {
                    writeln!(out, "            #[serde(skip_serializing_if = \"Option::is_none\")]")?;
                    writeln!(
                        out,
                        "            {}: Option<&'a {}>,",
                        rust_field,
                        self.rust_inner_as(nullable, self.link_key_type(field).as_deref())
                    )?;
                }
            }
        }
        writeln!(out, "        }}")?;
        writeln!(out, "        {}::Serialize::serialize(", SERDE)?;
        writeln!(out, "            &Out {{")?;
        writeln!(out, "                typename: \"{}\",", object.name)?;
        for field in &object.fields {
            let rust_field = field_name(&field.name);
            let borrow = match field.field_type {
                Type::NonNullType(_) => format!("&self.{}", rust_field),
                _ => format!("self.{}.as_ref()", rust_field),
            };
            writeln!(out, "                {}: {},", rust_field, borrow)?;
        }
        writeln!(out, "            }},")?;
        writeln!(out, "            serializer,")?;
        writeln!(out, "        )")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;

        // Reading: a visitor which checks the typename as soon as it reads it.
        writeln!(
            out,
            "/// Reads a [`{}`] from a JSON object, checking `{}` as soon as it is read, and requiring it unless",
            name, TYPENAME_FIELD
        )?;
        writeln!(out, "/// [`{}`] has read it already.", to_pascal_case(&interface.name))?;
        writeln!(out, "struct {} {{", visitor)?;
        writeln!(out, "    typename_required: bool,")?;
        writeln!(out, "}}\n")?;
        writeln!(out, "impl<'de> {}::de::Visitor<'de> for {} {{", SERDE, visitor)?;
        writeln!(out, "    type Value = {};\n", name)?;
        writeln!(
            out,
            "    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {{"
        )?;
        writeln!(out, "        formatter.write_str(\"a {}\")", object.name)?;
        writeln!(out, "    }}\n")?;
        writeln!(
            out,
            "    fn visit_map<A: {}::de::MapAccess<'de>>(self, mut map: A) -> Result<{}, A::Error> {{",
            SERDE, name
        )?;
        writeln!(out, "        use {}::de::Error;", SERDE)?;
        writeln!(out, "        let mut typename = false;")?;
        for field in &object.fields {
            writeln!(
                out,
                "        let mut {}: Option<{}> = None;",
                field_name(&field.name),
                self.field_rust_type(field)
            )?;
        }
        writeln!(out, "        while let Some(key) = map.next_key::<{}>()? {{", STR_TYPE)?;
        writeln!(out, "            match key.as_str() {{")?;
        writeln!(out, "                \"{}\" => {{", TYPENAME_FIELD)?;
        writeln!(
            out,
            "                    let found = map.next_value::<{}>()?;",
            STR_TYPE
        )?;
        writeln!(out, "                    if found != \"{}\" {{", object.name)?;
        writeln!(
            out,
            "                        return Err(A::Error::custom(format!(\"expected a {}, found a {{}}\", found)));",
            object.name
        )?;
        writeln!(out, "                    }}")?;
        writeln!(out, "                    typename = true;")?;
        writeln!(out, "                }}")?;
        for field in &object.fields {
            let rust = field_name(&field.name);
            writeln!(out, "                \"{}\" => {{", field.name)?;
            writeln!(out, "                    if {}.is_some() {{", rust)?;
            writeln!(
                out,
                "                        return Err(A::Error::duplicate_field(\"{}\"));",
                field.name
            )?;
            writeln!(out, "                    }}")?;
            writeln!(out, "                    {} = Some(map.next_value()?);", rust)?;
            writeln!(out, "                }}")?;
        }
        writeln!(out, "                _ => {{")?;
        writeln!(
            out,
            "                    map.next_value::<{}::de::IgnoredAny>()?;",
            SERDE
        )?;
        writeln!(out, "                }}")?;
        writeln!(out, "            }}")?;
        writeln!(out, "        }}")?;
        writeln!(out, "        if self.typename_required && !typename {{")?;
        writeln!(
            out,
            "            return Err(A::Error::missing_field(\"{}\"));",
            TYPENAME_FIELD
        )?;
        writeln!(out, "        }}")?;
        writeln!(out, "        Ok({} {{", name)?;
        for field in &object.fields {
            let rust = field_name(&field.name);
            match field.field_type {
                Type::NonNullType(_) => {
                    writeln!(
                        out,
                        "            {}: {}.ok_or_else(|| A::Error::missing_field(\"{}\"))?,",
                        rust, rust, field.name
                    )?;
                }
                // A missing nullable field reads as null.
                _ => {
                    writeln!(out, "            {}: {}.flatten(),", rust, rust)?;
                }
            }
        }
        writeln!(out, "        }})")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;

        for (type_name, required, wrap) in [(name.as_str(), true, ""), (untyped.as_str(), false, ".map(Self)")] {
            if !required {
                writeln!(
                    out,
                    "/// A [`{}`] read by [`{}`], which has read and checked its `{}` already.",
                    name,
                    to_pascal_case(&interface.name),
                    TYPENAME_FIELD
                )?;
                writeln!(out, "struct {}({});\n", untyped, name)?;
            }
            writeln!(out, "impl<'de> {}::Deserialize<'de> for {} {{", SERDE, type_name)?;
            writeln!(
                out,
                "    fn deserialize<D: {}::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {{",
                SERDE
            )?;
            writeln!(
                out,
                "        deserializer.deserialize_map({} {{ typename_required: {} }}){}",
                visitor, required, wrap
            )?;
            writeln!(out, "    }}")?;
            writeln!(out, "}}\n")?;
        }
        Ok(())
    }

    /// Writes an interface: an enum with a variant for each record type which implements it, told apart in JSON by
    /// `__typename`, with a method for each of the interface's fields.
    ///
    /// An interface with `@bruce_allow_unknown_variants` has one more variant, of the type its `variant` names, for a
    /// record whose `__typename` the schema does not define: it holds that typename, the interface's fields and the
    /// record's JSON, in fields the directive names too, and is written back as that JSON, so that a record of another
    /// publisher's type keeps every field, though not necessarily their order.
    fn generate_interface(&self, out: &mut String, interface: &InterfaceType<'_, String>) -> std::fmt::Result {
        const SERDE: &str = "bruce_graphql::serde";
        const JSON: &str = "bruce_graphql::serde_json";
        let name = to_pascal_case(&interface.name);
        let open = open_names(interface);
        let unknown = open.as_ref().map(|names| names.variant);
        let implementors: Vec<(String, &str)> = self
            .implementors(&interface.name)
            .into_iter()
            .map(|object| (to_pascal_case(&object.name), object.name.as_str()))
            .collect();
        // Every variant's Rust name: the implementors', then the unknown type's.
        let variants: Vec<&str> = implementors
            .iter()
            .map(|(rust, _)| rust.as_str())
            .chain(unknown)
            .collect();

        if let Some(names) = &open {
            self.generate_unknown(out, interface, names)?;
        }

        let default_doc = format!("The `{}` interface of {}.", interface.name, self.file_name);
        write_doc(out, "", interface.description.as_deref().unwrap_or(&default_doc), None)?;
        writeln!(out, "///")?;
        writeln!(
            out,
            "/// One of the types which implement it, told apart in JSON by its `{}`.",
            TYPENAME_FIELD
        )?;
        if let Some(unknown) = unknown {
            writeln!(
                out,
                "/// It is open: a record of a type the schema does not define is read as an [`{}`].",
                unknown
            )?;
        }
        writeln!(out, "#[derive(Clone, Debug, PartialEq)]")?;
        writeln!(out, "pub enum {} {{", name)?;
        for (rust, schema) in &implementors {
            writeln!(
                out,
                "    /// A [`{}`], whose `{}` is `\"{}\"`.",
                rust, TYPENAME_FIELD, schema
            )?;
            writeln!(out, "    {}({}),", rust, rust)?;
        }
        if let Some(unknown) = unknown {
            writeln!(
                out,
                "    /// An [`{}`], a record whose `{}` the schema does not define.",
                unknown, TYPENAME_FIELD
            )?;
            writeln!(out, "    {}({}),", unknown, unknown)?;
        }
        writeln!(out, "}}\n")?;

        writeln!(out, "impl {} {{", name)?;
        writeln!(
            out,
            "    /// The `{}` of each type which implements it, in the schema's order.",
            TYPENAME_FIELD
        )?;
        writeln!(
            out,
            "    pub const TYPENAMES: [&'static str; {}] = [",
            implementors.len()
        )?;
        for (_, schema) in &implementors {
            writeln!(out, "        \"{}\",", schema)?;
        }
        writeln!(out, "    ];\n")?;
        writeln!(out, "    /// This record's `{}`, the name of its type.", TYPENAME_FIELD)?;
        // A closed interface's typenames are the schema's; an open one's may come from the record.
        let lifetime = if unknown.is_some() { "" } else { "'static " };
        writeln!(out, "    pub fn typename(&self) -> &{}str {{", lifetime)?;
        writeln!(out, "        match self {{")?;
        for (rust, schema) in &implementors {
            writeln!(out, "            Self::{}(_) => \"{}\",", rust, schema)?;
        }
        if let Some(names) = &open {
            writeln!(
                out,
                "            Self::{}(record) => &record.{},",
                names.variant, names.typename
            )?;
        }
        writeln!(out, "        }}")?;
        writeln!(out, "    }}")?;
        for field in &interface.fields {
            let default_doc = format!("The `{}` field, whichever type the record is.", field.name);
            writeln!(out)?;
            write_doc(
                out,
                "    ",
                field.description.as_deref().unwrap_or(&default_doc),
                deprecation(&field.directives),
            )?;
            let (getter, returns, borrow) = self.getter(field, "record");
            writeln!(out, "    pub fn {}(&self) -> {} {{", getter, returns)?;
            writeln!(out, "        match self {{")?;
            for variant in &variants {
                writeln!(out, "            Self::{}(record) => {},", variant, borrow)?;
            }
            writeln!(out, "        }}")?;
            writeln!(out, "    }}")?;
        }
        writeln!(out, "}}\n")?;

        for variant in &variants {
            writeln!(out, "impl From<{}> for {} {{", variant, name)?;
            writeln!(out, "    fn from(record: {}) -> Self {{", variant)?;
            writeln!(out, "        Self::{}(record)", variant)?;
            writeln!(out, "    }}")?;
            writeln!(out, "}}\n")?;
            writeln!(out, "impl TryFrom<{}> for {} {{", name, variant)?;
            writeln!(out, "    /// The record, given back, when it is of another type.")?;
            writeln!(out, "    type Error = {};\n", name)?;
            writeln!(out, "    fn try_from(record: {}) -> Result<Self, {}> {{", name, name)?;
            writeln!(out, "        match record {{")?;
            writeln!(out, "            {}::{}(record) => Ok(record),", name, variant)?;
            if variants.len() > 1 {
                writeln!(out, "            other => Err(other),")?;
            }
            writeln!(out, "        }}")?;
            writeln!(out, "    }}")?;
            writeln!(out, "}}\n")?;
        }

        writeln!(out, "impl {}::Serialize for {} {{", SERDE, name)?;
        writeln!(
            out,
            "    fn serialize<S: {}::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {{",
            SERDE
        )?;
        writeln!(out, "        match self {{")?;
        for (rust, _) in &implementors {
            writeln!(
                out,
                "            Self::{}(record) => {}::Serialize::serialize(record, serializer),",
                rust, SERDE
            )?;
        }
        if let Some(names) = &open {
            writeln!(
                out,
                "            Self::{}(record) => {}::Serialize::serialize(&record.{}, serializer),",
                names.variant, SERDE, names.json
            )?;
        }
        writeln!(out, "        }}")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;

        // Serde reads the typename first, then the rest, which it holds in memory until it has found the typename.
        writeln!(out, "impl<'de> {}::Deserialize<'de> for {} {{", SERDE, name)?;
        writeln!(
            out,
            "    fn deserialize<D: {}::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {{",
            SERDE
        )?;
        writeln!(out, "        #[derive({}::Deserialize)]", SERDE)?;
        writeln!(
            out,
            "        #[serde(crate = \"{}\", tag = \"{}\")]",
            SERDE, TYPENAME_FIELD
        )?;
        writeln!(out, "        enum Tagged {{")?;
        for (rust, schema) in &implementors {
            writeln!(out, "            #[serde(rename = \"{}\")]", schema)?;
            writeln!(out, "            {}(__{}Untyped),", rust, rust)?;
        }
        writeln!(out, "        }}")?;
        let tagged_source = match &open {
            None => "deserializer",
            Some(names) => {
                // An interface allowing unknown variants reads the record as JSON first, to see whether the schema defines its type: a
                // known type is read as a closed interface reads it, and any other as the unknown type.
                writeln!(
                    out,
                    "        let __json = <{}::Value as {}::Deserialize>::deserialize(deserializer)?;",
                    JSON, SERDE
                )?;
                writeln!(
                    out,
                    "        let __typename = match __json.get(\"{}\") {{",
                    TYPENAME_FIELD
                )?;
                writeln!(
                    out,
                    "            Some({}::Value::String(typename)) => typename.clone(),",
                    JSON
                )?;
                writeln!(
                    out,
                    "            _ => return Err(<D::Error as {}::de::Error>::missing_field(\"{}\")),",
                    SERDE, TYPENAME_FIELD
                )?;
                writeln!(out, "        }};")?;
                writeln!(out, "        if !Self::TYPENAMES.contains(&__typename.as_str()) {{")?;
                writeln!(out, "            #[derive({}::Deserialize)]", SERDE)?;
                writeln!(out, "            #[serde(crate = \"{}\")]", SERDE)?;
                writeln!(out, "            struct Fields {{")?;
                let mut fields = String::new();
                self.write_fields(&mut fields, &interface.fields, "", false, true)?;
                for line in fields.lines() {
                    writeln!(out, "        {}", line)?;
                }
                writeln!(out, "            }}")?;
                writeln!(
                    out,
                    "            let fields = <Fields as {}::Deserialize>::deserialize(&__json)",
                    SERDE
                )?;
                writeln!(
                    out,
                    "                .map_err(<D::Error as {}::de::Error>::custom)?;",
                    SERDE
                )?;
                writeln!(
                    out,
                    "            return Ok(Self::{}({} {{",
                    names.variant, names.variant
                )?;
                writeln!(out, "                {}: __typename,", names.typename)?;
                for field in &interface.fields {
                    let rust_field = field_name(&field.name);
                    writeln!(out, "                {}: fields.{},", rust_field, rust_field)?;
                }
                writeln!(out, "                {}: __json,", names.json)?;
                writeln!(out, "            }}));")?;
                writeln!(out, "        }}")?;
                "__json"
            }
        };
        let map_error = if unknown.is_some() {
            format!(".map_err(<D::Error as {}::de::Error>::custom)?", SERDE)
        } else {
            "?".to_string()
        };
        writeln!(
            out,
            "        Ok(match <Tagged as {}::Deserialize>::deserialize({}){} {{",
            SERDE, tagged_source, map_error
        )?;
        for (rust, _) in &implementors {
            writeln!(out, "            Tagged::{}(record) => Self::{}(record.0),", rust, rust)?;
        }
        writeln!(out, "        }})")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;
        Ok(())
    }

    /// Writes the type for an interface's records of unknown types, named by its `@bruce_allow_unknown_variants`: the
    /// record's typename, the interface's fields, read from it, and the record's whole JSON, which is what is written
    /// back, each field named as the directive says.
    fn generate_unknown(
        &self,
        out: &mut String,
        interface: &InterfaceType<'_, String>,
        names: &OpenNames<'_>,
    ) -> std::fmt::Result {
        const JSON: &str = "bruce_graphql::serde_json";
        let name = to_pascal_case(&interface.name);
        writeln!(
            out,
            "/// A [`{}`] whose `{}` the schema does not define, such as another publisher's type: its typename, the",
            name, TYPENAME_FIELD
        )?;
        writeln!(
            out,
            "/// interface's fields, read from it, and its JSON, every field kept and written back, perhaps in another order."
        )?;
        writeln!(out, "#[derive(Clone, Debug, PartialEq)]")?;
        writeln!(out, "pub struct {} {{", names.variant)?;
        writeln!(
            out,
            "    /// The record's `{}`, which the schema does not define.",
            TYPENAME_FIELD
        )?;
        writeln!(out, "    {}: String,", names.typename)?;
        self.write_fields(out, &interface.fields, "", true, false)?;
        writeln!(out, "    /// The record as it was read, every field included.")?;
        writeln!(out, "    {}: {}::Value,", names.json, JSON)?;
        writeln!(out, "}}\n")?;

        writeln!(out, "impl {} {{", names.variant)?;
        writeln!(
            out,
            "    /// The record's `{}`, the name of its type, which the schema does not define.",
            TYPENAME_FIELD
        )?;
        writeln!(out, "    pub fn {}(&self) -> &str {{", names.typename)?;
        writeln!(out, "        &self.{}", names.typename)?;
        writeln!(out, "    }}\n")?;
        writeln!(out, "    /// The record as it was read, every field included.")?;
        writeln!(out, "    pub fn {}(&self) -> &{}::Value {{", names.json, JSON)?;
        writeln!(out, "        &self.{}", names.json)?;
        writeln!(out, "    }}")?;
        for field in &interface.fields {
            let default_doc = format!("The `{}` field.", field.name);
            writeln!(out)?;
            write_doc(
                out,
                "    ",
                field.description.as_deref().unwrap_or(&default_doc),
                deprecation(&field.directives),
            )?;
            let (getter, returns, borrow) = self.getter(field, "self");
            writeln!(out, "    pub fn {}(&self) -> {} {{", getter, returns)?;
            writeln!(out, "        {}", borrow)?;
            writeln!(out, "    }}")?;
        }
        writeln!(out, "}}\n")?;
        Ok(())
    }

    /// A field's getter: its name, its return type, and the expression which borrows it from `receiver`.
    ///
    /// A list is given as a slice, and a nullable field as an `Option` of a reference. A link's getter ends `_key`,
    /// since it gives the key, not the record, which a `StoredFoo`'s method of the field's own name follows the link to.
    fn getter(&self, field: &Field<'_, String>, receiver: &str) -> (String, String, String) {
        let rust_field = field_name(&field.name);
        let name = match link_key(field) {
            Some(_) => format!("{}_key", setter_name(&field.name)),
            None => rust_field.clone(),
        };
        let key = self.link_key_type(field);
        let (nullable, inner) = match &field.field_type {
            Type::NonNullType(inner) => (false, inner.as_ref()),
            other => (true, other),
        };
        let (returns, borrow) = match (nullable, inner) {
            (false, Type::ListType(item)) => (
                format!("&[{}]", self.rust_type_as(item, key.as_deref())),
                format!("&{}.{}", receiver, rust_field),
            ),
            (false, other) => (
                format!("&{}", self.rust_inner_as(other, key.as_deref())),
                format!("&{}.{}", receiver, rust_field),
            ),
            (true, Type::ListType(item)) => (
                format!("Option<&[{}]>", self.rust_type_as(item, key.as_deref())),
                format!("{}.{}.as_deref()", receiver, rust_field),
            ),
            (true, other) => (
                format!("Option<&{}>", self.rust_inner_as(other, key.as_deref())),
                format!("{}.{}.as_ref()", receiver, rust_field),
            ),
        };
        (name, returns, borrow)
    }

    /// How a field is held by a builder and a `StoredFoo`.
    fn slot<'f>(&self, field: &'f Field<'_, String>) -> Slot<'f> {
        if let Some(key) = link_key(field) {
            return Slot::Link {
                key,
                target: base_name(&field.field_type).to_string(),
            };
        }
        let Some(Kind::Object(name)) = self.kinds.get(base_name(&field.field_type)) else {
            return Slot::Plain;
        };
        let named_item = |item: &Type<'_, String>| match item {
            Type::NonNullType(inner) => matches!(inner.as_ref(), Type::NamedType(_)),
            _ => false,
        };
        let (nullable, list) = match &field.field_type {
            Type::NonNullType(inner) => match inner.as_ref() {
                Type::NamedType(_) => (false, false),
                Type::ListType(item) if named_item(item) => (false, true),
                _ => return Slot::Plain,
            },
            Type::NamedType(_) => (true, false),
            Type::ListType(item) if named_item(item) => (true, true),
            _ => return Slot::Plain,
        };
        Slot::Part {
            object: to_pascal_case(name),
            nullable,
            list,
        }
    }

    /// The scope a record type's keys are unique in: the interface it implements, or itself.
    fn scope_of(&self, name: &str) -> String {
        match self.objects.iter().find(|object| object.name == name) {
            Some(object) => match self.interface_of(object) {
                Some(interface) => interface.name.clone(),
                None => object.name.clone(),
            },
            None => name.to_string(),
        }
    }

    /// The fields a record type is found by, in the schema's order: those marked `@bruce_key`.
    fn keys_of(&self, object: &ObjectType<'_, String>) -> Vec<String> {
        object
            .fields
            .iter()
            .filter(|field| is_key(field))
            .map(|field| field.name.clone())
            .collect()
    }

    /// Whether an interface can be stored: every type which implements it can be.
    fn interface_storable(&self, interface: &InterfaceType<'_, String>) -> bool {
        self.implementors(&interface.name)
            .iter()
            .all(|object| !self.keys_of(object).is_empty())
    }

    /// The Rust type a link to `target` gives, stored: an `Arc` of a record type's `StoredFoo`, or an interface's
    /// enum of those.
    fn stored_type(&self, target: &str) -> String {
        match self.kinds.get(target) {
            Some(Kind::Interface(_)) => format!("Stored{}", to_pascal_case(target)),
            _ => format!("std::sync::Arc<Stored{}<'static>>", to_pascal_case(target)),
        }
    }

    /// Writes a record type's methods: a getter for each field, `builder`, `to_builder` and `into_builder`, and, if
    /// it can be stored, `store`.
    fn generate_record_methods(&self, out: &mut String, object: &ObjectType<'_, String>) -> std::fmt::Result {
        let name = to_pascal_case(&object.name);
        writeln!(out, "impl {} {{", name)?;
        for field in &object.fields {
            let default_doc = format!("The `{}` field.", field.name);
            write_doc(
                out,
                "    ",
                field.description.as_deref().unwrap_or(&default_doc),
                deprecation(&field.directives),
            )?;
            if let Some(key) = link_key(field) {
                writeln!(out, "    ///")?;
                writeln!(
                    out,
                    "    /// A link: the `{}` of the [`{}`] it links to, which [`Stored{}::{}`] follows.",
                    key,
                    to_pascal_case(base_name(&field.field_type)),
                    name,
                    field_name(&field.name)
                )?;
            }
            let (getter, returns, borrow) = self.getter(field, "self");
            writeln!(out, "    pub fn {}(&self) -> {} {{", getter, returns)?;
            writeln!(out, "        {}", borrow)?;
            writeln!(out, "    }}\n")?;
        }
        writeln!(
            out,
            "    /// A builder, with no fields set, to make a [`{}`] with.",
            name
        )?;
        writeln!(out, "    pub fn builder() -> {}Builder {{", name)?;
        writeln!(out, "        {}Builder::default()", name)?;
        writeln!(out, "    }}\n")?;
        writeln!(
            out,
            "    /// A builder holding a copy of this record, to make a changed one with, e.g. a new version."
        )?;
        writeln!(out, "    pub fn to_builder(&self) -> {}Builder {{", name)?;
        writeln!(out, "        self.clone().into_builder()")?;
        writeln!(out, "    }}\n")?;
        writeln!(out, "    /// A builder holding this record, which it consumes.")?;
        writeln!(out, "    pub fn into_builder(self) -> {}Builder {{", name)?;
        writeln!(out, "        {}Builder {{", name)?;
        for field in &object.fields {
            let rust = field_name(&field.name);
            let value = match self.slot(field) {
                Slot::Plain | Slot::Link { .. } if matches!(field.field_type, Type::NonNullType(_)) => {
                    format!("Some(self.{})", rust)
                }
                Slot::Plain | Slot::Link { .. } => format!("self.{}", rust),
                Slot::Part { object, nullable, list } => match (nullable, list) {
                    (false, false) => format!("self.{}.into_builder()", rust),
                    (true, false) => format!("self.{}.map({}::into_builder)", rust, object),
                    (false, true) => format!("self.{}.into_iter().map({}::into_builder).collect()", rust, object),
                    (true, true) => format!(
                        "self.{}.map(|parts| parts.into_iter().map({}::into_builder).collect())",
                        rust, object
                    ),
                },
            };
            writeln!(out, "            {}: {},", rust, value)?;
        }
        writeln!(out, "        }}")?;
        writeln!(out, "    }}")?;
        if !self.keys_of(object).is_empty() {
            writeln!(out)?;
            writeln!(
                out,
                "    /// Writes the record to a store, and gives it back stored; also how a record is copied to another store."
            )?;
            writeln!(
                out,
                "    pub async fn store(&self, store: &std::sync::Arc<bruce_graphql::store::CachedStore>) -> Result<{}, bruce_graphql::store::StoreError> {{",
                self.stored_type(&object.name)
            )?;
            writeln!(out, "        store.save(self).await")?;
            writeln!(out, "    }}")?;
        }
        writeln!(out, "}}\n")?;
        writeln!(out, "impl From<{}> for {}Builder {{", name, name)?;
        writeln!(out, "    fn from(record: {}) -> Self {{", name)?;
        writeln!(out, "        record.into_builder()")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;
        Ok(())
    }

    /// Writes a record type's builder: `with_` methods to chain, `set_`, `add_` and `clear_` methods which change it in
    /// place, a method giving the builder of each part held within the record, and `build`.
    ///
    /// A part, a record type held within this one, is held as its own builder, which `build` builds, so that a field
    /// missing anywhere in the record is reported with its path. A required list which is not given is empty.
    fn generate_builder(&self, out: &mut String, object: &ObjectType<'_, String>) -> std::fmt::Result {
        let name = to_pascal_case(&object.name);
        let builder = format!("{}Builder", name);
        writeln!(
            out,
            "/// Makes a [`{}`]: `with_` methods to chain, `set_`, `add_` and `clear_` methods to change it in place, and",
            name
        )?;
        writeln!(out, "/// `build`, which reports every required field not given.")?;
        writeln!(out, "#[derive(Clone, Debug, Default)]")?;
        writeln!(out, "pub struct {} {{", builder)?;
        for field in &object.fields {
            let rust = field_name(&field.name);
            let rust_type = match self.slot(field) {
                Slot::Plain | Slot::Link { .. } => format!("Option<{}>", self.field_inner(field)),
                Slot::Part { object, nullable, list } => match (nullable, list) {
                    (false, false) => format!("{}Builder", object),
                    (true, false) => format!("Option<{}Builder>", object),
                    (false, true) => format!("Vec<{}Builder>", object),
                    (true, true) => format!("Option<Vec<{}Builder>>", object),
                },
            };
            writeln!(out, "    {}: {},", rust, rust_type)?;
        }
        writeln!(out, "}}\n")?;

        writeln!(out, "impl {} {{", builder)?;
        for field in &object.fields {
            self.write_builder_methods(out, field)?;
        }
        writeln!(
            out,
            "    /// The record, or an error listing every required field not given, by its path."
        )?;
        writeln!(
            out,
            "    pub fn build(self) -> Result<{}, bruce_graphql::record::BuildError> {{",
            name
        )?;
        writeln!(out, "        let mut missing = Vec::new();")?;
        writeln!(out, "        match self.build_at(\"\", &mut missing) {{")?;
        writeln!(out, "            Some(record) if missing.is_empty() => Ok(record),")?;
        writeln!(
            out,
            "            _ => Err(bruce_graphql::record::BuildError {{ record: \"{}\", missing }}),",
            object.name
        )?;
        writeln!(out, "        }}")?;
        writeln!(out, "    }}\n")?;
        writeln!(
            out,
            "    /// Builds the record found at `path` within another, adding the paths of the fields it lacks to `missing`."
        )?;
        writeln!(
            out,
            "    fn build_at(self, path: &str, missing: &mut Vec<String>) -> Option<{}> {{",
            name
        )?;
        for field in &object.fields {
            let rust = field_name(&field.name);
            let local = format!("__{}", setter_name(&field.name));
            let required = matches!(field.field_type, Type::NonNullType(_));
            let list = list_depth(&field.field_type) > 0;
            let part_list = |object: &str| {
                format!(
                    "{{\n            let parts: Vec<Option<{}>> = parts\n                .into_iter()\n                .enumerate()\n                .map(|(i, part)| part.build_at(&format!(\"{{}}{}[{{}}].\", path, i), missing))\n                .collect();\n            parts.into_iter().collect::<Option<Vec<{}>>>()\n        }}",
                    object, field.name, object
                )
            };
            match self.slot(field) {
                Slot::Plain | Slot::Link { .. } => {
                    if !required {
                        writeln!(out, "        let {} = Some(self.{});", local, rust)?;
                    } else if list {
                        writeln!(out, "        let {} = Some(self.{}.unwrap_or_default());", local, rust)?;
                    } else {
                        writeln!(out, "        let {} = self.{};", local, rust)?;
                        writeln!(out, "        if {}.is_none() {{", local)?;
                        writeln!(out, "            missing.push(format!(\"{{}}{}\", path));", field.name)?;
                        writeln!(out, "        }}")?;
                    }
                }
                Slot::Part { object, nullable, list } => match (nullable, list) {
                    (false, false) => {
                        writeln!(
                            out,
                            "        let {} = self.{}.build_at(&format!(\"{{}}{}.\", path), missing);",
                            local, rust, field.name
                        )?;
                    }
                    (true, false) => {
                        writeln!(out, "        let {} = match self.{} {{", local, rust)?;
                        writeln!(
                            out,
                            "            Some(part) => part.build_at(&format!(\"{{}}{}.\", path), missing).map(Some),",
                            field.name
                        )?;
                        writeln!(out, "            None => Some(None),")?;
                        writeln!(out, "        }};")?;
                    }
                    (false, true) => {
                        writeln!(out, "        let parts = self.{};", rust)?;
                        writeln!(out, "        let {} = {};", local, part_list(&object))?;
                    }
                    (true, true) => {
                        writeln!(out, "        let {} = match self.{} {{", local, rust)?;
                        writeln!(out, "            Some(parts) => {}.map(Some),", part_list(&object))?;
                        writeln!(out, "            None => Some(None),")?;
                        writeln!(out, "        }};")?;
                    }
                },
            }
        }
        writeln!(out, "        Some({} {{", name)?;
        for field in &object.fields {
            writeln!(
                out,
                "            {}: __{}?,",
                field_name(&field.name),
                setter_name(&field.name)
            )?;
        }
        writeln!(out, "        }})")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;
        Ok(())
    }

    /// The Rust type of a field without its outer `Option`: a link's is its key's.
    fn field_inner(&self, field: &Field<'_, String>) -> String {
        let key = self.link_key_type(field);
        match &field.field_type {
            Type::NonNullType(inner) => self.rust_inner_as(inner, key.as_deref()),
            other => self.rust_inner_as(other, key.as_deref()),
        }
    }

    /// The Rust type of an item of a list field, or `None` if the field is not a list.
    fn item_type(&self, field: &Field<'_, String>) -> Option<String> {
        let key = self.link_key_type(field);
        let inner = match &field.field_type {
            Type::NonNullType(inner) => inner.as_ref(),
            other => other,
        };
        match inner {
            Type::ListType(item) => Some(self.rust_type_as(item, key.as_deref())),
            _ => None,
        }
    }

    /// Writes a builder's methods for one field.
    fn write_builder_methods(&self, out: &mut String, field: &Field<'_, String>) -> std::fmt::Result {
        let rust = field_name(&field.name);
        let n = setter_name(&field.name);
        let nullable = !matches!(field.field_type, Type::NonNullType(_));
        // A `with_` method, which takes the builder and gives it back, calling the `set_` method of the same name.
        let with = |out: &mut String,
                    doc: &str,
                    suffix: &str,
                    generics: &str,
                    parameter: &str,
                    argument: &str|
         -> std::fmt::Result {
            writeln!(out, "    /// {}", doc)?;
            writeln!(
                out,
                "    pub fn with_{}{}{}(mut self, {}) -> Self {{",
                n, suffix, generics, parameter
            )?;
            writeln!(out, "        self.set_{}{}({});", n, suffix, argument)?;
            writeln!(out, "        self")?;
            writeln!(out, "    }}\n")?;
            Ok(())
        };
        // A method which changes the builder in place.
        let in_place = |out: &mut String,
                        doc: &str,
                        method: &str,
                        generics: &str,
                        parameter: &str,
                        body: &str|
         -> std::fmt::Result {
            writeln!(out, "    /// {}", doc)?;
            writeln!(
                out,
                "    pub fn {}{}(&mut self, {}) -> &mut Self {{",
                method, generics, parameter
            )?;
            writeln!(out, "        {}", body)?;
            writeln!(out, "        self")?;
            writeln!(out, "    }}\n")?;
            Ok(())
        };
        match self.slot(field) {
            Slot::Plain => match self.item_type(field) {
                None => {
                    let t = self.field_inner(field);
                    let parameter = format!("value: impl Into<{}>", t);
                    with(out, &format!("Sets `{}`.", field.name), "", "", &parameter, "value")?;
                    in_place(
                        out,
                        &format!("Sets `{}`.", field.name),
                        &format!("set_{}", n),
                        "",
                        &parameter,
                        &format!("self.{} = Some(value.into());", rust),
                    )?;
                }
                Some(item) => {
                    let parameter = format!("values: impl IntoIterator<Item = impl Into<{}>>", item);
                    with(out, &format!("Sets `{}`.", field.name), "", "", &parameter, "values")?;
                    in_place(
                        out,
                        &format!("Sets `{}`.", field.name),
                        &format!("set_{}", n),
                        "",
                        &parameter,
                        &format!("self.{} = Some(values.into_iter().map(Into::into).collect());", rust),
                    )?;
                    in_place(
                        out,
                        &format!("Adds a value to the end of `{}`.", field.name),
                        &format!("add_{}", n),
                        "",
                        &format!("value: impl Into<{}>", item),
                        &format!("self.{}.get_or_insert_with(Vec::new).push(value.into());", rust),
                    )?;
                }
            },
            Slot::Link { key, target } => {
                let target_rust = to_pascal_case(&target);
                let key_of = format!("record.{}().clone()", field_name(key));
                match self.item_type(field) {
                    None => {
                        let doc = format!("Links `{}` to a [`{}`], by its `{}`.", field.name, target_rust, key);
                        let parameter = format!("record: &{}", target_rust);
                        with(out, &doc, "", "", &parameter, "record")?;
                        in_place(
                            out,
                            &doc,
                            &format!("set_{}", n),
                            "",
                            &parameter,
                            &format!("self.{} = Some({});", rust, key_of),
                        )?;
                        let doc = format!("Sets `{}` to a `{}` of a [`{}`].", field.name, key, target_rust);
                        let parameter = format!("key: impl Into<{}>", self.field_inner(field));
                        with(out, &doc, "_key", "", &parameter, "key")?;
                        in_place(
                            out,
                            &doc,
                            &format!("set_{}_key", n),
                            "",
                            &parameter,
                            &format!("self.{} = Some(key.into());", rust),
                        )?;
                    }
                    Some(item) => {
                        let item_of = if item.starts_with("Option<") {
                            format!("Some({})", key_of)
                        } else {
                            key_of.clone()
                        };
                        let doc = format!("Links `{}` to [`{}`]s, by their `{}`.", field.name, target_rust, key);
                        let parameter = format!("records: impl IntoIterator<Item = &'r {}>", target_rust);
                        with(out, &doc, "", "<'r>", &parameter, "records")?;
                        in_place(
                            out,
                            &doc,
                            &format!("set_{}", n),
                            "<'r>",
                            &parameter,
                            &format!(
                                "self.{} = Some(records.into_iter().map(|record| {}).collect());",
                                rust, item_of
                            ),
                        )?;
                        in_place(
                            out,
                            &format!("Adds a link to a [`{}`] to the end of `{}`.", target_rust, field.name),
                            &format!("add_{}", n),
                            "",
                            &format!("record: &{}", target_rust),
                            &format!("self.{}.get_or_insert_with(Vec::new).push({});", rust, item_of),
                        )?;
                        let doc = format!("Sets `{}` to `{}`s of [`{}`]s.", field.name, key, target_rust);
                        let parameter = format!("keys: impl IntoIterator<Item = impl Into<{}>>", item);
                        with(out, &doc, "_keys", "", &parameter, "keys")?;
                        in_place(
                            out,
                            &doc,
                            &format!("set_{}_keys", n),
                            "",
                            &parameter,
                            &format!("self.{} = Some(keys.into_iter().map(Into::into).collect());", rust),
                        )?;
                    }
                }
            }
            Slot::Part {
                object,
                nullable: _,
                list,
            } => {
                let part = format!("{}Builder", object);
                if !list {
                    let doc = format!(
                        "Sets `{}` from a [`{}`], or the builder of one, which `build` builds.",
                        field.name, object
                    );
                    let parameter = format!("value: impl Into<{}>", part);
                    with(out, &doc, "", "", &parameter, "value")?;
                    let value = if nullable { "Some(value.into())" } else { "value.into()" };
                    in_place(
                        out,
                        &doc,
                        &format!("set_{}", n),
                        "",
                        &parameter,
                        &format!("self.{} = {};", rust, value),
                    )?;
                    writeln!(
                        out,
                        "    /// The builder of `{}`, to change it in place{}.",
                        field.name,
                        if nullable { ", made empty if there is none" } else { "" }
                    )?;
                    writeln!(out, "    pub fn {}(&mut self) -> &mut {} {{", rust, part)?;
                    if nullable {
                        writeln!(out, "        self.{}.get_or_insert_with(Default::default)", rust)?;
                    } else {
                        writeln!(out, "        &mut self.{}", rust)?;
                    }
                    writeln!(out, "    }}\n")?;
                } else {
                    let doc = format!(
                        "Sets `{}` from [`{}`]s, or the builders of them, which `build` builds.",
                        field.name, object
                    );
                    let parameter = format!("values: impl IntoIterator<Item = impl Into<{}>>", part);
                    with(out, &doc, "", "", &parameter, "values")?;
                    let collected = "values.into_iter().map(Into::into).collect()";
                    in_place(
                        out,
                        &doc,
                        &format!("set_{}", n),
                        "",
                        &parameter,
                        &if nullable {
                            format!("self.{} = Some({});", rust, collected)
                        } else {
                            format!("self.{} = {};", rust, collected)
                        },
                    )?;
                    in_place(
                        out,
                        &format!(
                            "Adds a [`{}`], or the builder of one, to the end of `{}`.",
                            object, field.name
                        ),
                        &format!("add_{}", n),
                        "",
                        &format!("value: impl Into<{}>", part),
                        &if nullable {
                            format!("self.{}.get_or_insert_with(Vec::new).push(value.into());", rust)
                        } else {
                            format!("self.{}.push(value.into());", rust)
                        },
                    )?;
                    writeln!(
                        out,
                        "    /// The builders of `{}`, to change in place{}.",
                        field.name,
                        if nullable { ", made empty if there are none" } else { "" }
                    )?;
                    writeln!(out, "    pub fn {}(&mut self) -> &mut Vec<{}> {{", rust, part)?;
                    if nullable {
                        writeln!(out, "        self.{}.get_or_insert_with(Vec::new)", rust)?;
                    } else {
                        writeln!(out, "        &mut self.{}", rust)?;
                    }
                    writeln!(out, "    }}\n")?;
                }
            }
        }
        if nullable {
            writeln!(out, "    /// Leaves `{}` out.", field.name)?;
            writeln!(out, "    pub fn clear_{}(&mut self) -> &mut Self {{", n)?;
            writeln!(out, "        self.{} = None;", rust)?;
            writeln!(out, "        self")?;
            writeln!(out, "    }}\n")?;
        }
        Ok(())
    }

    /// Writes a record type's `StoredFoo`: the record, or a part of one, with the store it is in, whose methods follow
    /// its links and give its parts, stored; and, if the type can be stored, its `Storable` implementation.
    fn generate_stored(&self, out: &mut String, object: &ObjectType<'_, String>) -> std::fmt::Result {
        const STORE: &str = "bruce_graphql::store";
        let name = to_pascal_case(&object.name);
        let stored = format!("Stored{}", name);
        writeln!(
            out,
            "/// A [`{}`] in a store, or a part of a record in one, with the store, to follow its links: it dereferences to",
            name
        )?;
        writeln!(
            out,
            "/// the record, and its methods of a link's name read the records the link links to."
        )?;
        writeln!(out, "#[derive(Debug)]")?;
        writeln!(out, "pub struct {}<'a> {{", stored)?;
        writeln!(out, "    record: {}::Held<'a, {}>,", STORE, name)?;
        writeln!(out, "    store: std::sync::Arc<{}::CachedStore>,", STORE)?;
        writeln!(out, "}}\n")?;
        writeln!(out, "impl<'a> {}<'a> {{", stored)?;
        writeln!(out, "    /// The store the record is in.")?;
        writeln!(
            out,
            "    pub fn store_of(this: &Self) -> &std::sync::Arc<{}::CachedStore> {{",
            STORE
        )?;
        writeln!(out, "        &this.store")?;
        writeln!(out, "    }}\n")?;
        writeln!(out, "    /// A part of a stored record.")?;
        writeln!(
            out,
            "    fn __part(record: &'a {}, store: std::sync::Arc<{}::CachedStore>) -> Self {{",
            name, STORE
        )?;
        writeln!(
            out,
            "        {} {{ record: {}::Held::Part(record), store }}",
            stored, STORE
        )?;
        writeln!(out, "    }}")?;
        for field in &object.fields {
            let rust = field_name(&field.name);
            let nullable = !matches!(field.field_type, Type::NonNullType(_));
            match self.slot(field) {
                Slot::Plain => {}
                Slot::Part {
                    object: part,
                    nullable,
                    list,
                } => {
                    let part_stored = format!("Stored{}", part);
                    let make = format!("{}::__part(part, self.store.clone())", part_stored);
                    let (returns, body) = match (nullable, list) {
                        (false, false) => (
                            format!("{}<'_>", part_stored),
                            format!("{}::__part(&self.record.{}, self.store.clone())", part_stored, rust),
                        ),
                        (true, false) => (
                            format!("Option<{}<'_>>", part_stored),
                            format!("self.record.{}.as_ref().map(|part| {})", rust, make),
                        ),
                        (false, true) => (
                            format!("Vec<{}<'_>>", part_stored),
                            format!("self.record.{}.iter().map(|part| {}).collect()", rust, make),
                        ),
                        (true, true) => (
                            format!("Option<Vec<{}<'_>>>", part_stored),
                            format!(
                                "self.record.{}.as_ref().map(|parts| parts.iter().map(|part| {}).collect())",
                                rust, make
                            ),
                        ),
                    };
                    writeln!(out)?;
                    writeln!(out, "    /// `{}`, stored, to follow its links.", field.name)?;
                    writeln!(out, "    pub fn {}(&self) -> {} {{", rust, returns)?;
                    writeln!(out, "        {}", body)?;
                    writeln!(out, "    }}")?;
                }
                Slot::Link { key, target } => {
                    let target_rust = to_pascal_case(&target);
                    let target_stored = self.stored_type(&target);
                    let make_key = |value: &str| {
                        format!(
                            "{}::Key::new(\"{}\", \"{}\", {})?",
                            STORE,
                            self.scope_of(&target),
                            key,
                            value
                        )
                    };
                    let load = |value: &str| format!("self.store.load::<{}>({}).await?", target_rust, make_key(value));
                    writeln!(out)?;
                    match self.item_type(field) {
                        None => {
                            writeln!(
                                out,
                                "    /// The [`{}`] `{}` links to, from the cache while anything holds it, or read from the store.",
                                target_rust, field.name
                            )?;
                            if nullable {
                                writeln!(
                                    out,
                                    "    pub async fn {}(&self) -> Result<Option<{}>, {}::StoreError> {{",
                                    rust, target_stored, STORE
                                )?;
                                writeln!(out, "        Ok(match &self.record.{} {{", rust)?;
                                writeln!(out, "            Some(value) => Some({}),", load("value"))?;
                                writeln!(out, "            None => None,")?;
                                writeln!(out, "        }})")?;
                            } else {
                                writeln!(
                                    out,
                                    "    pub async fn {}(&self) -> Result<{}, {}::StoreError> {{",
                                    rust, target_stored, STORE
                                )?;
                                writeln!(out, "        Ok({})", load(&format!("&self.record.{}", rust)))?;
                            }
                            writeln!(out, "    }}\n")?;
                            writeln!(
                                out,
                                "    /// The [`{}`] `{}` links to if the cache has it, without reading the store.",
                                target_rust, field.name
                            )?;
                            writeln!(
                                out,
                                "    pub fn {}_cached(&self) -> Option<{}> {{",
                                setter_name(&field.name),
                                target_stored
                            )?;
                            let value = if nullable {
                                format!("self.record.{}.as_ref()?", rust)
                            } else {
                                format!("&self.record.{}", rust)
                            };
                            writeln!(
                                out,
                                "        let key = {}::Key::new(\"{}\", \"{}\", {}).ok()?;",
                                STORE,
                                self.scope_of(&target),
                                key,
                                value
                            )?;
                            writeln!(out, "        self.store.cached::<{}>(&key)", target_rust)?;
                            writeln!(out, "    }}")?;
                        }
                        Some(item) => {
                            let item_nullable = item.starts_with("Option<");
                            let item_stored = if item_nullable {
                                format!("Option<{}>", target_stored)
                            } else {
                                target_stored.clone()
                            };
                            let list_type = format!("Vec<{}>", item_stored);
                            writeln!(
                                out,
                                "    /// The [`{}`]s `{}` links to, in its order, from the cache while anything holds them, or read",
                                target_rust, field.name
                            )?;
                            writeln!(out, "    /// from the store.")?;
                            writeln!(
                                out,
                                "    pub async fn {}(&self) -> Result<{}, {}::StoreError> {{",
                                rust,
                                if nullable {
                                    format!("Option<{}>", list_type)
                                } else {
                                    list_type
                                },
                                STORE
                            )?;
                            if nullable {
                                writeln!(out, "        let Some(values) = &self.record.{} else {{", rust)?;
                                writeln!(out, "            return Ok(None);")?;
                                writeln!(out, "        }};")?;
                            } else {
                                writeln!(out, "        let values = &self.record.{};", rust)?;
                            }
                            writeln!(out, "        let mut records = Vec::with_capacity(values.len());")?;
                            writeln!(out, "        for value in values {{")?;
                            if item_nullable {
                                writeln!(out, "            records.push(match value {{")?;
                                writeln!(out, "                Some(value) => Some({}),", load("value"))?;
                                writeln!(out, "                None => None,")?;
                                writeln!(out, "            }});")?;
                            } else {
                                writeln!(out, "            records.push({});", load("value"))?;
                            }
                            writeln!(out, "        }}")?;
                            writeln!(
                                out,
                                "        Ok({})",
                                if nullable { "Some(records)" } else { "records" }
                            )?;
                            writeln!(out, "    }}")?;
                        }
                    }
                }
            }
        }
        writeln!(out, "}}\n")?;
        writeln!(out, "impl std::ops::Deref for {}<'_> {{", stored)?;
        writeln!(out, "    type Target = {};\n", name)?;
        writeln!(out, "    fn deref(&self) -> &{} {{", name)?;
        writeln!(out, "        self.record.get()")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;

        let keys = self.keys_of(object);
        if keys.is_empty() {
            return Ok(());
        }
        let scope = self.scope_of(&object.name);
        writeln!(out, "impl {}::Storable for {} {{", STORE, name)?;
        writeln!(out, "    type Stored = std::sync::Arc<{}<'static>>;\n", stored)?;
        writeln!(
            out,
            "    fn keys(&self) -> Result<Vec<{}::Key>, {}::StoreError> {{",
            STORE, STORE
        )?;
        writeln!(out, "        Ok(vec![")?;
        for key in &keys {
            writeln!(
                out,
                "            {}::Key::new(\"{}\", \"{}\", &self.{})?,",
                STORE,
                scope,
                key,
                field_name(key)
            )?;
        }
        writeln!(out, "        ])")?;
        writeln!(out, "    }}\n")?;
        writeln!(
            out,
            "    fn wrap(record: Self, store: std::sync::Arc<{}::CachedStore>) -> Self::Stored {{",
            STORE
        )?;
        writeln!(
            out,
            "        std::sync::Arc::new({} {{ record: {}::Held::Whole(record), store }})",
            stored, STORE
        )?;
        writeln!(out, "    }}\n")?;
        writeln!(
            out,
            "    fn cache_entry(stored: &Self::Stored) -> std::sync::Arc<dyn std::any::Any + Send + Sync> {{"
        )?;
        writeln!(out, "        stored.clone()")?;
        writeln!(out, "    }}\n")?;
        writeln!(
            out,
            "    fn from_cache(entry: std::sync::Arc<dyn std::any::Any + Send + Sync>) -> Option<Self::Stored> {{"
        )?;
        writeln!(out, "        entry.downcast::<{}<'static>>().ok()", stored)?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;
        Ok(())
    }

    /// Writes an interface's stored form, an enum of its types' `StoredFoo`s, and, if it can be stored, its
    /// `Storable` implementation and `store` method.
    fn generate_stored_interface(&self, out: &mut String, interface: &InterfaceType<'_, String>) -> std::fmt::Result {
        const STORE: &str = "bruce_graphql::store";
        let name = to_pascal_case(&interface.name);
        let stored = format!("Stored{}", name);
        let implementors: Vec<(String, &str)> = self
            .implementors(&interface.name)
            .into_iter()
            .map(|object| (to_pascal_case(&object.name), object.name.as_str()))
            .collect();
        writeln!(
            out,
            "/// A [`{}`] in a store: whichever type it is, stored, to follow its links.",
            name
        )?;
        writeln!(out, "#[derive(Clone, Debug)]")?;
        writeln!(out, "pub enum {} {{", stored)?;
        for (rust, _) in &implementors {
            writeln!(out, "    /// A [`{}`], stored.", rust)?;
            writeln!(out, "    {}(std::sync::Arc<Stored{}<'static>>),", rust, rust)?;
        }
        writeln!(out, "}}\n")?;
        writeln!(out, "impl {} {{", stored)?;
        writeln!(out, "    /// The record's `{}`, the name of its type.", TYPENAME_FIELD)?;
        writeln!(out, "    pub fn typename(&self) -> &'static str {{")?;
        writeln!(out, "        match self {{")?;
        for (rust, schema) in &implementors {
            writeln!(out, "            Self::{}(_) => \"{}\",", rust, schema)?;
        }
        writeln!(out, "        }}")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;
        if !self.interface_storable(interface) {
            return Ok(());
        }

        writeln!(out, "impl {} {{", name)?;
        writeln!(
            out,
            "    /// Writes the record to a store, and gives it back stored; also how a record is copied to another store."
        )?;
        writeln!(
            out,
            "    pub async fn store(&self, store: &std::sync::Arc<{}::CachedStore>) -> Result<{}, {}::StoreError> {{",
            STORE, stored, STORE
        )?;
        writeln!(out, "        store.save(self).await")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;

        writeln!(out, "impl {}::Storable for {} {{", STORE, name)?;
        writeln!(out, "    type Stored = {};\n", stored)?;
        writeln!(
            out,
            "    fn keys(&self) -> Result<Vec<{}::Key>, {}::StoreError> {{",
            STORE, STORE
        )?;
        writeln!(out, "        match self {{")?;
        for (rust, _) in &implementors {
            writeln!(
                out,
                "            Self::{}(record) => <{} as {}::Storable>::keys(record),",
                rust, rust, STORE
            )?;
        }
        writeln!(out, "        }}")?;
        writeln!(out, "    }}\n")?;
        writeln!(
            out,
            "    fn wrap(record: Self, store: std::sync::Arc<{}::CachedStore>) -> Self::Stored {{",
            STORE
        )?;
        writeln!(out, "        match record.typename() {{")?;
        for (rust, schema) in &implementors {
            writeln!(
                out,
                "            \"{}\" => {}::{}(<{} as {}::Storable>::wrap(",
                schema, stored, rust, rust, STORE
            )?;
            writeln!(
                out,
                "                {}::try_from(record).ok().expect(\"the typename was matched\"),",
                rust
            )?;
            writeln!(out, "                store,")?;
            writeln!(out, "            )),")?;
        }
        writeln!(
            out,
            "            other => unreachable!(\"{} has no type {{}}\", other),",
            interface.name
        )?;
        writeln!(out, "        }}")?;
        writeln!(out, "    }}\n")?;
        writeln!(
            out,
            "    fn cache_entry(stored: &Self::Stored) -> std::sync::Arc<dyn std::any::Any + Send + Sync> {{"
        )?;
        writeln!(out, "        match stored {{")?;
        for (rust, _) in &implementors {
            writeln!(
                out,
                "            {}::{}(record) => record.clone() as std::sync::Arc<dyn std::any::Any + Send + Sync>,",
                stored, rust
            )?;
        }
        writeln!(out, "        }}")?;
        writeln!(out, "    }}\n")?;
        writeln!(
            out,
            "    fn from_cache(entry: std::sync::Arc<dyn std::any::Any + Send + Sync>) -> Option<Self::Stored> {{"
        )?;
        for (rust, _) in &implementors {
            writeln!(
                out,
                "        let entry = match entry.downcast::<Stored{}<'static>>() {{",
                rust
            )?;
            writeln!(
                out,
                "            Ok(record) => return Some({}::{}(record)),",
                stored, rust
            )?;
            writeln!(out, "            Err(entry) => entry,")?;
            writeln!(out, "        }};")?;
        }
        writeln!(out, "        None")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;
        Ok(())
    }

    /// Writes the parts both kinds of enum share: the type, `ALL`, `name`, `VALUES` and the `RecordEnum` impl.
    /// `literals` is given for an enum of literals, which are what it is written as in JSON.
    fn generate_enum_common(
        &self,
        out: &mut String,
        enum_type: &EnumType<'_, String>,
        derives: &str,
        literals: Option<&[LiteralText]>,
    ) -> std::fmt::Result {
        let rust_name = to_pascal_case(&enum_type.name);
        let default_doc = format!("The `{}` enum of {}.", enum_type.name, self.file_name);
        write_doc(out, "", enum_type.description.as_deref().unwrap_or(&default_doc), None)?;
        writeln!(
            out,
            "#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash{})]",
            derives
        )?;
        if !derives.is_empty() {
            writeln!(out, "#[serde(crate = \"bruce_graphql::serde\")]")?;
        }
        writeln!(out, "pub enum {} {{", rust_name)?;
        for value in &enum_type.values {
            let default_doc = format!("The `{}` value.", value.name);
            write_doc(
                out,
                "    ",
                value.description.as_deref().unwrap_or(&default_doc),
                deprecation(&value.directives),
            )?;
            if !derives.is_empty() {
                writeln!(out, "    #[serde(rename = \"{}\")]", value.name)?;
            }
            writeln!(out, "    {},", to_pascal_case(&value.name))?;
        }
        writeln!(out, "}}\n")?;

        writeln!(out, "impl {} {{", rust_name)?;
        writeln!(
            out,
            "    /// Every value, in the schema's order, e.g. to match on; `VALUES` holds each with its details."
        )?;
        writeln!(
            out,
            "    pub const ALL: [{}; {}] = [",
            rust_name,
            enum_type.values.len()
        )?;
        for value in &enum_type.values {
            writeln!(out, "        {}::{},", rust_name, to_pascal_case(&value.name))?;
        }
        writeln!(out, "    ];\n")?;
        writeln!(out, "    /// The value's name in the schema.")?;
        writeln!(out, "    pub const fn name(self) -> &'static str {{")?;
        writeln!(out, "        match self {{")?;
        for value in &enum_type.values {
            writeln!(
                out,
                "            {}::{} => \"{}\",",
                rust_name,
                to_pascal_case(&value.name),
                value.name
            )?;
        }
        writeln!(out, "        }}")?;
        writeln!(out, "    }}\n")?;

        // Descriptions as Rust string literals: `{:?}` escapes quotes, backslashes and new lines as Rust does.
        let literal = |text: &Option<String>| match text {
            Some(text) => format!("Some({:?})", text.trim()),
            None => "None".to_string(),
        };
        writeln!(
            out,
            "    /// Every value with its name, description and the text it is written as in JSON, in the same"
        )?;
        writeln!(
            out,
            "    /// order as `ALL`, e.g. for a user interface to offer them from."
        )?;
        writeln!(
            out,
            "    pub const VALUES: [bruce_graphql::record::EnumValue<{}>; {}] = [",
            rust_name,
            enum_type.values.len()
        )?;
        for (i, value) in enum_type.values.iter().enumerate() {
            // The text the value is written as in JSON: its literal as the registered check gave it, or its name.
            let serialized = match literals {
                Some(literals) => &literals[i].serialized,
                None => &value.name,
            };
            writeln!(out, "        bruce_graphql::record::EnumValue {{")?;
            writeln!(
                out,
                "            value: {}::{},",
                rust_name,
                to_pascal_case(&value.name)
            )?;
            writeln!(out, "            name: \"{}\",", value.name)?;
            writeln!(out, "            description: {},", literal(&value.description))?;
            writeln!(out, "            serialized: {:?},", serialized)?;
            writeln!(out, "        }},")?;
        }
        writeln!(out, "    ];")?;
        writeln!(out, "}}\n")?;

        writeln!(out, "impl bruce_graphql::record::RecordEnum for {} {{", rust_name)?;
        writeln!(out, "    const NAME: &'static str = \"{}\";", enum_type.name)?;
        writeln!(
            out,
            "    const DESCRIPTION: Option<&'static str> = {};",
            literal(&enum_type.description)
        )?;
        writeln!(
            out,
            "    const VALUES: &'static [bruce_graphql::record::EnumValue<Self>] = &{}::VALUES;",
            rust_name
        )?;
        writeln!(out, "}}\n")?;
        Ok(())
    }

    /// Writes an enum which serializes as its values' names.
    fn generate_enum(&self, out: &mut String, enum_type: &EnumType<'_, String>) -> std::fmt::Result {
        self.generate_enum_common(
            out,
            enum_type,
            ", bruce_graphql::serde::Serialize, bruce_graphql::serde::Deserialize",
            None,
        )?;
        Ok(())
    }

    /// Writes an enum of literals: constants holding each value's literal, methods between the two, and JSON holding
    /// the chosen value's literal, written as the registered check gave it and read in any form the type reads.
    ///
    /// Its names come from the directive: for `@bruce_id(id: ...)`, the constants end `_ID`, and the methods are
    /// `bruce_id()` and `from_bruce_id()`.
    fn generate_literal_enum(
        &self,
        out: &mut String,
        enum_type: &EnumType<'_, String>,
        literal: &LiteralEnum,
    ) -> std::fmt::Result {
        let rust_name = to_pascal_case(&enum_type.name);
        let rust_type = &literal.rust_type;
        let method = to_snake_case(&literal.directive);
        self.generate_enum_common(out, enum_type, "", Some(&literal.values))?;
        let constant = |name: &str| format!("{}_{}", to_constant_case(name), to_constant_case(&literal.argument));

        writeln!(out, "impl {} {{", rust_name)?;
        for (value, text) in enum_type.values.iter().zip(&literal.values) {
            writeln!(
                out,
                "    /// The `{}` of `{}`, `{}` in the schema.",
                literal.argument, value.name, text.schema
            )?;
            writeln!(
                out,
                "    pub const {}: {} = {}::from_literal({:?});\n",
                constant(&value.name),
                rust_type,
                rust_type,
                text.serialized
            )?;
        }
        writeln!(out, "    /// The value's `{}`.", literal.argument)?;
        writeln!(out, "    pub const fn {}(self) -> {} {{", method, rust_type)?;
        writeln!(out, "        match self {{")?;
        for value in &enum_type.values {
            writeln!(
                out,
                "            {}::{} => Self::{},",
                rust_name,
                to_pascal_case(&value.name),
                constant(&value.name)
            )?;
        }
        writeln!(out, "        }}")?;
        writeln!(out, "    }}\n")?;
        writeln!(
            out,
            "    /// The value with this `{}`, if there is one.",
            literal.argument
        )?;
        writeln!(
            out,
            "    pub fn from_{}({}: &{}) -> Option<Self> {{",
            method,
            field_name(&literal.argument),
            rust_type
        )?;
        writeln!(
            out,
            "        Self::ALL.into_iter().find(|value| value.{}() == *{})",
            method,
            field_name(&literal.argument)
        )?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;

        writeln!(
            out,
            "// Evaluates every constant at compile time, so that the type's from_literal agrees with its check."
        )?;
        writeln!(out, "const _: () = {{")?;
        for value in &enum_type.values {
            writeln!(out, "    let _ = {}::{};", rust_name, constant(&value.name))?;
        }
        writeln!(out, "}};\n")?;

        writeln!(out, "impl bruce_graphql::serde::Serialize for {} {{", rust_name)?;
        writeln!(
            out,
            "    fn serialize<S: bruce_graphql::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {{"
        )?;
        // The value's `serialized` text, so that JSON holds exactly what `VALUES` says it does.
        writeln!(out, "        serializer.serialize_str(match self {{")?;
        for (value, text) in enum_type.values.iter().zip(&literal.values) {
            writeln!(
                out,
                "            {}::{} => {:?},",
                rust_name,
                to_pascal_case(&value.name),
                text.serialized
            )?;
        }
        writeln!(out, "        }})")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;
        writeln!(
            out,
            "impl<'de> bruce_graphql::serde::Deserialize<'de> for {} {{",
            rust_name
        )?;
        writeln!(out, "    fn deserialize<D: bruce_graphql::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {{")?;
        writeln!(
            out,
            "        let literal = <{} as bruce_graphql::serde::Deserialize>::deserialize(deserializer)?;",
            rust_type
        )?;
        writeln!(out, "        Self::from_{}(&literal).ok_or_else(|| {{", method)?;
        writeln!(
            out,
            "            <D::Error as bruce_graphql::serde::de::Error>::custom(format!(\"{{}} is not a {}\", literal))",
            enum_type.name
        )?;
        writeln!(out, "        }})")?;
        writeln!(out, "    }}")?;
        writeln!(out, "}}\n")?;
        Ok(())
    }
}

/// The name a type refers to, beneath its lists and non-null markers.
fn base_name<'t>(field_type: &'t Type<'_, String>) -> &'t str {
    match field_type {
        Type::NamedType(name) => name,
        Type::ListType(inner) | Type::NonNullType(inner) => base_name(inner),
    }
}

/// The key a link field names with `@bruce_link(key: "...")`, if it is a link whose directive is well formed.
fn link_key<'f>(field: &'f Field<'_, String>) -> Option<&'f str> {
    let directive = field.directives.iter().find(|d| d.name == LINK_DIRECTIVE)?;
    match directive.arguments.as_slice() {
        [(name, Value::String(key))] if name == "key" => Some(key),
        _ => None,
    }
}

/// The names an interface's `@bruce_allow_unknown_variants` gives, if it has the directive with its three string
/// arguments, in any order, and no others.
fn open_names<'i>(interface: &'i InterfaceType<'_, String>) -> Option<OpenNames<'i>> {
    let directive = interface.directives.iter().find(|d| d.name == OPEN_DIRECTIVE)?;
    if directive.arguments.len() != OPEN_ARGUMENTS.len() {
        return None;
    }
    let argument = |wanted: &str| {
        directive.arguments.iter().find_map(|(name, value)| match value {
            Value::String(text) if name == wanted => Some(text.as_str()),
            _ => None,
        })
    };
    Some(OpenNames {
        variant: argument(OPEN_ARGUMENTS[0])?,
        typename: argument(OPEN_ARGUMENTS[1])?,
        json: argument(OPEN_ARGUMENTS[2])?,
    })
}

/// Whether a field is one of its type's keys, marked `@bruce_key`.
fn is_key(field: &Field<'_, String>) -> bool {
    field.directives.iter().any(|d| d.name == KEY_DIRECTIVE)
}

/// How many lists a type expression is within: 0 for a single value, 1 for a list, 2 for a list of lists.
fn list_depth(field_type: &Type<'_, String>) -> usize {
    match field_type {
        Type::NamedType(_) => 0,
        Type::NonNullType(inner) => list_depth(inner),
        Type::ListType(item) => 1 + list_depth(item),
    }
}

/// The name a field's `set_` method has after `set_`: its Rust name, without the `r#` of a keyword.
fn setter_name(name: &str) -> String {
    field_name(name).trim_start_matches("r#").to_string()
}

/// The record type or interface a field embeds, alone or in a list, if it embeds one.
fn embedded_object<'k>(kinds: &'k HashMap<String, Kind>, field_type: &Type<'_, String>) -> Option<&'k str> {
    match kinds.get(base_name(field_type)) {
        Some(Kind::Object(name) | Kind::Interface(name)) => Some(name),
        _ => None,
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

/// How a builder and a `StoredFoo` hold a field.
enum Slot<'f> {
    /// A value: a string, a number, a scalar, an enum, an interface held within the record, or a list of them.
    Plain,
    /// A link, holding the `key` of a record of the `target` type or interface.
    Link { key: &'f str, target: String },
    /// A record type held within the record, alone or in a list, whose builder the record's builder holds.
    Part { object: String, nullable: bool, list: bool },
}

/// An enum whose values are literals of a registered type, with the directive's names and each value's literal.
struct LiteralEnum {
    directive: String,
    argument: String,
    rust_type: String,
    values: Vec<LiteralText>,
}

/// A literal as the schema spells it, and as the registered check gave it, which is how it is written in JSON.
struct LiteralText {
    schema: String,
    serialized: String,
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
fn write_doc(out: &mut String, indent: &str, text: &str, deprecated: Option<String>) -> std::fmt::Result {
    for line in text.trim().lines() {
        writeln!(out, "{}/// {}", indent, line.trim_end())?;
    }
    if let Some(reason) = deprecated {
        writeln!(out, "{}///\n{}/// Deprecated: {}", indent, indent, reason)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two registered literals: `@bruce_id(id: ...)`, whose check removes hyphens and upper-cases what is not `bad`,
    /// and `@other_id(id: ...)`.
    fn test_literals() -> Vec<Literal> {
        let check = |text: &str| match text {
            "bad" => Err("not a test ID".to_string()),
            _ => Ok(text.replace('-', "").to_uppercase()),
        };
        ["bruce_id", "other_id"]
            .into_iter()
            .map(|directive| Literal {
                directive: directive.to_string(),
                argument: "id".to_string(),
                rust_type: "test::Id".to_string(),
                check: Box::new(check),
            })
            .collect()
    }

    fn generate(schema: &str) -> Result<String, Vec<String>> {
        let types = DEFAULT_SCALARS
            .iter()
            .map(|(name, rust)| (name.to_string(), rust.to_string()))
            .chain([("BruceId".to_string(), "bruce_graphql::bruce_id::BruceId".to_string())])
            .collect();
        try_generate(schema, "test.graphql", &types, &test_literals(), "test")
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
        assert!(all.contains("no type implements Named"), "{all}");
        assert!(all.contains("a union is not supported"), "{all}");
        assert!(all.contains("an input type is not supported"), "{all}");
        assert!(all.contains("scalar Money has no Rust type"), "{all}");
        assert!(all.contains("A.b has the unknown type Missing"), "{all}");
        assert!(all.contains("A.c takes arguments"), "{all}");
    }

    #[test]
    fn unknown_variants_are_named_by_the_developer_and_cannot_be_stored() {
        let errors = generate(
            r#"
            interface NoNames @bruce_allow_unknown_variants(variant: "OtherNoNames") { a: Int }
            type A implements NoNames { a: Int }
            interface BadNames @bruce_allow_unknown_variants(variant: "not a name", typename: "Kind", json: "type") {
              b: Int
            }
            type B implements BadNames { b: Int }
            interface Clash @bruce_allow_unknown_variants(variant: "B", typename: "c", json: "same") { c: Int }
            type C implements Clash { c: Int }
            interface Same @bruce_allow_unknown_variants(variant: "OtherSame", typename: "raw", json: "raw") { d: Int }
            type D implements Same { d: Int }
            interface Keyed @bruce_allow_unknown_variants(variant: "OtherKeyed", typename: "kind", json: "raw") {
              id: Int! @bruce_key
            }
            type E implements Keyed { id: Int! @bruce_key }
            "#,
        )
        .unwrap_err();
        let all = errors.join("\n");
        assert!(
            all.contains("@bruce_allow_unknown_variants takes three arguments, variant, typename, json"),
            "{all}"
        );
        assert!(
            all.contains("BadNames's variant \"not a name\" is not a Rust type name"),
            "{all}"
        );
        assert!(
            all.contains("BadNames's typename \"Kind\" is not a Rust field name"),
            "{all}"
        );
        assert!(
            all.contains("BadNames's json \"type\" is not a Rust field name"),
            "{all}"
        );
        assert!(
            all.contains("Clash's variant B is a name the schema already uses"),
            "{all}"
        );
        assert!(
            all.contains("Clash's typename c is the name of one of its fields"),
            "{all}"
        );
        assert!(
            all.contains("Same's typename and json are both raw, which must differ"),
            "{all}"
        );
        assert!(all.contains("Keyed allows unknown variants and can be stored"), "{all}");
    }

    #[test]
    fn unknown_variants_have_the_type_and_fields_the_developer_names() {
        let code = generate(
            r#"
            interface Named @bruce_allow_unknown_variants(variant: "OtherNamed", typename: "kind", json: "raw") {
              name: String!
              json: Int
            }
            type Person implements Named { name: String!, json: Int, age: Int }
            "#,
        )
        .unwrap();
        assert!(code.contains("pub struct OtherNamed {"), "{code}");
        assert!(code.contains("    OtherNamed(OtherNamed),"), "{code}");
        assert!(code.contains("    pub fn kind(&self) -> &str {"), "{code}");
        assert!(
            code.contains("    pub fn raw(&self) -> &bruce_graphql::serde_json::Value {"),
            "{code}"
        );
        assert!(code.contains("pub fn typename(&self) -> &str {"), "{code}");
        assert!(!code.contains("    typename: String,"), "{code}");
    }

    #[test]
    fn literal_enums_need_a_valid_literal_on_every_value_of_one_kind_and_no_repeats() {
        let errors = generate(
            r#"
            enum Half { A @bruce_id(id: "1-000-001"), B }
            enum Repeated { A @bruce_id(id: "1-000-001"), B @bruce_id(id: "1000001") }
            enum Misspelt { A @bruce_ids(id: "1-000-001") }
            enum Invalid { A @bruce_id(id: "bad") }
            enum WrongArgument { A @bruce_id(key: "1") }
            enum Mixed { A @bruce_id(id: "1"), B @other_id(id: "2") }
            "#,
        )
        .unwrap_err();
        let all = errors.join("\n");
        for expected in [
            "either every value of Half has @bruce_id",
            "Repeated.B has the same @bruce_id as A",
            "@bruce_ids is not a directive records use here",
            "Invalid.A: not a test ID",
            "@bruce_id takes one argument, id, a string",
            "Mixed uses @bruce_id and @other_id: an enum's values are all of one kind",
        ] {
            assert!(all.contains(expected), "missing {expected:?} in:\n{all}");
        }
        assert_eq!(errors.len(), 6, "{all}");
    }

    #[test]
    fn a_literal_enum_takes_its_names_and_text_from_the_registration() {
        let code = generate(r#"enum Policy { "Owners rule." OWNERS @bruce_id(id: "z-1") }"#).unwrap();
        for expected in [
            "    /// The `id` of `OWNERS`, `z-1` in the schema.\n    pub const OWNERS_ID: test::Id = test::Id::from_literal(\"Z1\");",
            "    pub const fn bruce_id(self) -> test::Id {",
            "    pub fn from_bruce_id(id: &test::Id) -> Option<Self> {",
            "            serialized: \"Z1\",",
            "            Policy::Owners => \"Z1\",",
        ] {
            assert!(code.contains(expected), "missing {expected:?} in:\n{code}");
        }
    }

    #[test]
    fn a_type_which_embeds_itself_is_refused_directly_in_a_list_or_through_another_type() {
        let errors = generate(
            r#"
            type Node { name: String!, parent: Node }
            type Tree { children: [Tree!]! }
            type A { b: B }
            type B { a: [A] }
            type Leaf { name: String! }
            type Branch { leaves: [Leaf!]!, first: Leaf }
            "#,
        )
        .unwrap_err();
        let all = errors.join("\n");
        assert!(
            all.contains("Node.parent embeds Node, which contains Node again"),
            "{all}"
        );
        assert!(
            all.contains("Tree.children embeds Tree, which contains Tree again"),
            "{all}"
        );
        assert!(all.contains("A.b embeds B, which contains A again"), "{all}");
        assert!(all.contains("B.a embeds A, which contains B again"), "{all}");
        assert!(
            !all.contains("Branch"),
            "embedding another type, which does not loop, is fine: {all}"
        );
        assert_eq!(errors.len(), 4, "{all}");
    }

    #[test]
    fn records_have_no_lifetimes_whether_or_not_they_hold_strings() {
        let code = generate(
            "scalar Int64\ntype Count { value: Int64!, name: String, inner: Inner }\ntype Inner { s: String! }",
        )
        .unwrap();
        assert!(code.contains("pub struct Count {"), "{code}");
        assert!(code.contains("    value: bruce_graphql::types::Int64,"), "{code}");
        assert!(code.contains("    name: Option<String>,"), "{code}");
        assert!(code.contains("    inner: Option<Inner>,"), "{code}");
        // Only the stored views of records, which may borrow a part of one, have a lifetime.
        assert!(
            !code.contains("pub struct Count<") && !code.contains("pub struct Inner<"),
            "{code}"
        );
        assert!(code.contains("pub struct StoredCount<'a> {"), "{code}");
    }

    #[test]
    fn a_field_cannot_take_the_name_of_a_records_method() {
        let errors = generate("type T { builder: Int!, store: Int, ok: Int }").unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(
            errors[0].ends_with("T.builder: a field cannot be called builder, which records use as a method's name")
        );
    }

    #[test]
    fn a_type_is_storable_when_it_has_a_key() {
        let code = generate(
            r#"
            type Node { id: ID! @bruce_key, part: Part }
            type Part { n: Int! }
            "#,
        )
        .unwrap();
        assert!(
            code.contains("impl bruce_graphql::store::Storable for Node {"),
            "{code}"
        );
        assert!(!code.contains("Storable for Part"), "{code}");
        assert!(
            code.contains("    pub fn part(&self) -> Option<StoredPart<'_>> {"),
            "{code}"
        );
        assert!(
            code.contains("    pub fn part(&mut self) -> &mut PartBuilder {"),
            "{code}"
        );
    }

    #[test]
    fn interfaces_and_the_types_which_implement_them_are_checked() {
        let errors = generate(
            r#"
            scalar BruceId
            interface Record { objectId: BruceId!, author: BruceId, typename: String }
            interface Other { id: BruceId! }
            interface Lonely { id: BruceId! }
            type Missing implements Record { author: BruceId, typename: String }
            type Narrowed implements Record { objectId: BruceId!, author: BruceId!, typename: String }
            type Twice implements Record & Other { objectId: BruceId!, author: BruceId, typename: String, id: BruceId! }
            type Stranger implements Nobody { id: BruceId! }
            type Fine implements Other { id: BruceId!, extra: String }
            "#,
        )
        .unwrap_err();
        let all = errors.join("\n");
        for expected in [
            "Missing implements Record but has no field objectId",
            "Narrowed.author is BruceId!, but Record.author is BruceId",
            "Twice implements more than one interface",
            "Stranger implements Nobody, which is not an interface",
            "Record.typename: an interface's field cannot be called typename",
            "no type implements Lonely",
        ] {
            assert!(all.contains(expected), "missing {expected:?} in:\n{all}");
        }
        assert!(!all.contains("Fine"), "a type may add fields of its own: {all}");
        assert_eq!(errors.len(), 6, "{all}");
    }

    #[test]
    fn an_interface_is_an_enum_of_the_types_which_implement_it() {
        let code = generate(
            r#"
            scalar BruceId
            type Principal { name: String! }
            "The fields every stored record carries."
            interface Record { "The object's ID." objectId: BruceId!, author: BruceId }
            type PrincipalRecord implements Record { objectId: BruceId!, author: BruceId, payload: Principal! }
            type Note implements Record { objectId: BruceId!, author: BruceId, text: String! }
            "#,
        )
        .unwrap();
        for expected in [
            "pub struct PrincipalRecord {",
            "    payload: Principal,",
            "pub enum Record {",
            "    PrincipalRecord(PrincipalRecord),",
            "    Note(Note),",
            "    /// The object's ID.\n    pub fn object_id(&self) -> &bruce_graphql::bruce_id::BruceId {",
            "    pub fn author(&self) -> Option<&bruce_graphql::bruce_id::BruceId> {",
            "                typename: \"PrincipalRecord\",",
            "impl TryFrom<Record> for Note {",
            "#[serde(crate = \"bruce_graphql::serde\", tag = \"__typename\")]",
        ] {
            assert!(code.contains(expected), "missing {expected:?} in:\n{code}");
        }
        assert!(!code.contains("pub struct Record"), "{code}");
    }

    #[test]
    fn a_field_may_hold_an_interface_but_not_one_which_contains_it() {
        let errors = generate(
            r#"
            interface Shape { name: String! }
            type Circle implements Shape { name: String! }
            type Group implements Shape { name: String!, members: [Shape!]! }
            type Drawing { shapes: [Shape!]! }
            "#,
        )
        .unwrap_err();
        let all = errors.join("\n");
        assert!(
            all.contains("Group.members embeds Shape, which contains Group again"),
            "{all}"
        );
        assert_eq!(errors.len(), 1, "{all}");
    }

    #[test]
    fn links_are_checked() {
        let errors = generate(
            r#"
            type Target {
              id: ID! @bruce_key
              name: String!
              maybe: ID @bruce_key
              many: [ID!]! @bruce_key
              inner: Inner! @bruce_key
              via: Target @bruce_link(key: "id") @bruce_key
              argued: ID! @bruce_key(on: "x")
            }
            type Inner { x: Int }
            type Links {
              noKey: Target @bruce_link
              notRecord: String @bruce_link(key: "id")
              missing: Target @bruce_link(key: "nope")
              unmarked: Target @bruce_link(key: "name")
              lists: [[Target!]!] @bruce_link(key: "id")
            }
            interface Shared { id: ID! @bruce_key, owner: Target @bruce_link(key: "id") }
            type Differs implements Shared { id: ID!, owner: Target }
            "#,
        )
        .unwrap_err();
        let all = errors.join("\n");
        for expected in [
            "@bruce_link takes one argument, key, a string",
            "Links.notRecord links to String, which is not a record type or interface",
            "Links.missing links by nope, which Target does not have",
            "Links.unmarked links by Target.name, which is not a key of Target: mark it @bruce_key",
            "Target.maybe cannot be a key",
            "Target.many cannot be a key",
            "Target.inner cannot be a key",
            "Target.via cannot be a key",
            "@bruce_key takes no arguments",
            "Links.lists is a list of lists, which cannot be a link",
            "Differs.id must be marked @bruce_key exactly as Shared.id is",
            "Differs.owner must link as Shared.owner does, with the same key",
        ] {
            assert!(all.contains(expected), "missing {expected:?} in:\n{all}");
        }
        assert_eq!(errors.len(), 12, "{all}");
    }

    #[test]
    fn links_may_form_loops_which_embedding_may_not() {
        let code = generate(
            r#"
            type Node { id: ID! @bruce_key, parent: Node @bruce_link(key: "id"), children: [Node!]! @bruce_link(key: "id") }
            "#,
        )
        .unwrap();
        assert!(code.contains("    parent: Option<String>,"), "{code}");
        assert!(code.contains("    children: Vec<String>,"), "{code}");
        let errors = generate("type Node { id: ID!, parent: Node }").unwrap_err();
        assert!(errors[0].ends_with("link to it with @bruce_link instead"), "{errors:?}");
    }

    #[test]
    fn a_link_holds_its_key_is_set_by_a_builder_and_followed_when_stored() {
        let code = generate(
            r#"
            scalar BruceId
            interface Record { objectId: BruceId! @bruce_key }
            type PrincipalRecord implements Record { objectId: BruceId! @bruce_key, name: String! @bruce_key }
            type Links {
              one: PrincipalRecord! @bruce_link(key: "objectId")
              maybe: PrincipalRecord @bruce_link(key: "objectId")
              many: [PrincipalRecord!]! @bruce_link(key: "objectId")
              gaps: [PrincipalRecord] @bruce_link(key: "objectId")
              any: Record @bruce_link(key: "objectId")
              byName: PrincipalRecord @bruce_link(key: "name")
            }
            "#,
        )
        .unwrap();
        for expected in [
            "    one: bruce_graphql::bruce_id::BruceId,",
            "    maybe: Option<bruce_graphql::bruce_id::BruceId>,",
            "    many: Vec<bruce_graphql::bruce_id::BruceId>,",
            "    gaps: Option<Vec<Option<bruce_graphql::bruce_id::BruceId>>>,",
            "    by_name: Option<String>,",
            "    /// A link: the `objectId` of the [`PrincipalRecord`] it links to, which [`StoredLinks::one`] follows.",
            "    pub fn one_key(&self) -> &bruce_graphql::bruce_id::BruceId {",
            "    pub fn gaps_key(&self) -> Option<&[Option<bruce_graphql::bruce_id::BruceId>]> {",
            "    pub fn set_one(&mut self, record: &PrincipalRecord) -> &mut Self {\n        \
             self.one = Some(record.object_id().clone());",
            "    pub fn with_one_key(mut self, key: impl Into<bruce_graphql::bruce_id::BruceId>) -> Self {",
            "    pub fn set_many<'r>(&mut self, records: impl IntoIterator<Item = &'r PrincipalRecord>) -> &mut Self {\n        \
             self.many = Some(records.into_iter().map(|record| record.object_id().clone()).collect());",
            "        self.gaps = Some(records.into_iter().map(|record| Some(record.object_id().clone())).collect());",
            "    pub fn add_many(&mut self, record: &PrincipalRecord) -> &mut Self {",
            "    pub fn set_any(&mut self, record: &Record) -> &mut Self {\n        \
             self.any = Some(record.object_id().clone());",
            "    pub async fn one(&self) -> Result<std::sync::Arc<StoredPrincipalRecord<'static>>, \
             bruce_graphql::store::StoreError> {",
            "    pub async fn gaps(&self) -> Result<Option<Vec<Option<std::sync::Arc<StoredPrincipalRecord<'static>>>>>, \
             bruce_graphql::store::StoreError> {",
            "    pub async fn any(&self) -> Result<Option<StoredRecord>, bruce_graphql::store::StoreError> {",
            "    pub fn maybe_cached(&self) -> Option<std::sync::Arc<StoredPrincipalRecord<'static>>> {",
            // Its two keys, in the schema's order, both in Record's scope.
            "            bruce_graphql::store::Key::new(\"Record\", \"objectId\", &self.object_id)?,\n            \
             bruce_graphql::store::Key::new(\"Record\", \"name\", &self.name)?,",
            "impl bruce_graphql::store::Storable for Record {",
        ] {
            assert!(code.contains(expected), "missing {expected:?} in:\n{code}");
        }
    }

    #[test]
    fn keywords_are_raw_and_other_names_are_renamed() {
        let code = generate("type T { type: String!, createdAt: Int!, self: Int! }").unwrap();
        assert!(code.contains("    r#type: String,"), "{code}");
        assert!(
            code.contains("#[serde(rename = \"createdAt\")]\n    created_at: i32,"),
            "{code}"
        );
        assert!(code.contains("#[serde(rename = \"self\")]\n    self_: i32,"), "{code}");
    }
}
