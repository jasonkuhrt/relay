/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

//! A one-shot build exports facts after persistence. The caller owns extension
//! execution and any additional output. No project code runs in the compiler.

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::io::BufWriter;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

use common::Location;
use graphql_ir::Argument;
use graphql_ir::ConditionValue;
use graphql_ir::ConstantValue;
use graphql_ir::Directive;
use graphql_ir::Field;
use graphql_ir::ProvidedVariableMetadata;
use graphql_ir::Selection;
use graphql_ir::VariableDefinition;
use intern::Lookup;
use relay_codegen::QueryID;
use relay_transforms::Programs;
use relay_transforms::is_operation_preloadable;
use schema::SDLSchema;
use schema::Schema;
use schema::Type;
use schema::TypeReference;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use crate::Artifact;
use crate::ArtifactContent;
use crate::build_project::generate_extra_artifacts::GenerateExtraArtifactsFn;

#[derive(Default)]
pub struct ExtensionData {
    projects: Arc<Mutex<BTreeMap<String, Project>>>,
}

impl ExtensionData {
    pub fn collect_with(&self, next: GenerateExtraArtifactsFn) -> GenerateExtraArtifactsFn {
        let projects = Arc::clone(&self.projects);
        Box::new(move |config, project, schema, programs, artifacts| {
            let data = project_data(schema, programs, artifacts);
            projects
                .lock()
                .unwrap()
                .insert(project.name.to_string(), data);
            next(config, project, schema, programs, artifacts)
        })
    }

    pub fn write(&self, path: &Path) -> io::Result<()> {
        let file = File::create_new(path)?;
        let mut writer = BufWriter::new(file);
        let projects = self.projects.lock().unwrap();
        #[derive(Serialize)]
        struct Snapshot<'a> {
            version: u32,
            projects: &'a BTreeMap<String, Project>,
        }
        serde_json::to_writer(
            &mut writer,
            &Snapshot {
                version: 1,
                projects: &projects,
            },
        )?;
        writer.write_all(b"\n")?;
        writer.flush()
    }
}

#[derive(Serialize)]
struct Project {
    operations: BTreeMap<String, Operation>,
    fragments: BTreeMap<String, Fragment>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    mode: Mode,
    artifact_path: String,
    is_preloadable: bool,
    directives: Vec<AppliedDirective>,
    kind: String,
    id: Option<String>,
    location: Location,
    variables: Variables,
    reader_variables: Variables,
    normalization_variables: Variables,
    selections: Vec<Selected>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Fragment {
    directives: Vec<AppliedDirective>,
    type_condition: &'static str,
    location: Location,
    selections: Vec<Selected>,
}

type Variables = BTreeMap<&'static str, Variable>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Variable {
    directives: Vec<AppliedDirective>,
    r#type: Reference,
    location: Location,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Reference {
    name: &'static str,
    non_null: bool,
    lists: Vec<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    Server,
    Client,
    Updatable,
}

fn project_data(schema: &SDLSchema, programs: &Programs, artifacts: &[Artifact]) -> Project {
    let mut operations = BTreeMap::new();
    for artifact in artifacts {
        let (reader, normalization, id) = match &artifact.content {
            ArtifactContent::Operation {
                reader_operation,
                normalization_operation,
                id_and_text_hash,
                ..
            } => (
                reader_operation.as_ref(),
                Some(normalization_operation.as_ref()),
                id_and_text_hash.as_ref(),
            ),
            ArtifactContent::UpdatableQuery {
                reader_operation, ..
            } => (reader_operation.as_ref(), None, None),
            _ => continue,
        };
        let server = normalization
            .and_then(|op| programs.operation_text.operation(op.name.item))
            .map(AsRef::as_ref);
        let definition = server.unwrap_or(reader);
        operations.insert(
            definition.name.item.to_string(),
            Operation {
                mode: match (server, normalization) {
                    (Some(_), _) => Mode::Server,
                    (None, Some(_)) => Mode::Client,
                    (None, None) => Mode::Updatable,
                },
                artifact_path: artifact.path.to_string_lossy().replace('\\', "/"),
                is_preloadable: normalization.is_some_and(is_operation_preloadable),
                directives: directives(&definition.directives),
                kind: definition.kind.to_string(),
                id: match id {
                    Some(QueryID::Persisted { id, .. }) => Some(id.clone()),
                    _ => None,
                },
                location: definition.name.location,
                variables: server
                    .map(|op| variables(schema, &op.variable_definitions))
                    .unwrap_or_default(),
                reader_variables: variables(schema, &reader.variable_definitions),
                normalization_variables: normalization
                    .map(|op| variables(schema, &op.variable_definitions))
                    .unwrap_or_default(),
                selections: selections(schema, &definition.selections),
            },
        );
    }
    let fragments = programs
        .operation_text
        .fragments()
        .map(|fragment| {
            (
                fragment.name.item.to_string(),
                Fragment {
                    directives: directives(&fragment.directives),
                    type_condition: schema.get_type_name(fragment.type_condition).lookup(),
                    location: fragment.name.location,
                    selections: selections(schema, &fragment.selections),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    Project {
        operations,
        fragments,
    }
}

fn type_reference(schema: &SDLSchema, mut ty: &TypeReference<Type>) -> Reference {
    let mut lists = Vec::new();
    loop {
        let non_null = ty.is_non_null();
        if let TypeReference::NonNull(inner) = ty {
            ty = inner;
        }
        match ty {
            TypeReference::List(inner) => {
                lists.push(non_null);
                ty = inner;
            }
            TypeReference::Named(name) => {
                return Reference {
                    name: schema.get_type_name(*name).lookup(),
                    non_null,
                    lists,
                };
            }
            TypeReference::NonNull(_) => unreachable!("nested non-null"),
        }
    }
}

fn variables(schema: &SDLSchema, definitions: &[VariableDefinition]) -> Variables {
    definitions
        .iter()
        .map(|def| {
            (
                def.name.item.0.lookup(),
                Variable {
                    directives: directives(&def.directives),
                    r#type: type_reference(schema, &def.type_),
                    location: def.name.location,
                    default_value: def.default_value.as_ref().map(|v| constant(&v.item)),
                    provider: ProvidedVariableMetadata::find(&def.directives)
                        .map(|p| p.module_name.lookup()),
                },
            )
        })
        .collect()
}

fn constant(value: &ConstantValue) -> Value {
    match value {
        ConstantValue::Int(i) => json!(i),
        ConstantValue::Float(f) => json!(f.as_float()),
        ConstantValue::String(s) | ConstantValue::Enum(s) => json!(s.lookup()),
        ConstantValue::Boolean(b) => json!(b),
        ConstantValue::Null() => Value::Null,
        ConstantValue::List(items) => Value::Array(items.iter().map(constant).collect()),
        ConstantValue::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|field| (field.name.item.0.to_string(), constant(&field.value.item)))
                .collect(),
        ),
    }
}

#[derive(Serialize)]
struct AppliedDirective {
    name: &'static str,
    location: Location,
    arguments: Arguments,
}

fn directives(input: &[Directive]) -> Vec<AppliedDirective> {
    input
        .iter()
        .filter(|d| d.data.is_none())
        .map(|d| AppliedDirective {
            name: d.name.item.0.lookup(),
            location: d.location,
            arguments: arguments(&d.arguments),
        })
        .collect()
}

type Arguments = BTreeMap<&'static str, ArgumentValue>;

#[derive(Serialize)]
struct ArgumentValue {
    location: Location,
    value: Input,
}

#[derive(Serialize)]
#[serde(tag = "kind")]
enum Input {
    Variable { name: &'static str },
    Literal { value: Value },
    List { items: Vec<Input> },
    Object { fields: Arguments },
}

fn input(value: &graphql_ir::Value) -> Input {
    match value {
        graphql_ir::Value::Constant(value) => Input::Literal {
            value: constant(value),
        },
        graphql_ir::Value::Variable(variable) => Input::Variable {
            name: variable.name.item.0.lookup(),
        },
        graphql_ir::Value::List(values) => Input::List {
            items: values.iter().map(input).collect(),
        },
        graphql_ir::Value::Object(fields) => Input::Object {
            fields: arguments(fields),
        },
    }
}

fn arguments(args: &[Argument]) -> Arguments {
    args.iter()
        .map(|arg| {
            (
                arg.name.item.0.lookup(),
                ArgumentValue {
                    location: arg.value.location,
                    value: input(&arg.value.item),
                },
            )
        })
        .collect()
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all_fields = "camelCase")]
enum Selected {
    Field {
        arguments: Arguments,
        directives: Vec<AppliedDirective>,
        parent_type: Option<&'static str>,
        name: &'static str,
        alias: Option<&'static str>,
        r#type: Reference,
        location: Location,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        selections: Vec<Selected>,
    },
    InlineFragment {
        directives: Vec<AppliedDirective>,
        type_condition: Option<&'static str>,
        location: Location,
        selections: Vec<Selected>,
    },
    FragmentSpread {
        arguments: Arguments,
        directives: Vec<AppliedDirective>,
        name: String,
        location: Location,
    },
    Condition {
        condition: Value,
        passing_value: bool,
        location: Location,
        selections: Vec<Selected>,
    },
}

fn field(schema: &SDLSchema, node: &impl Field, children: &[Selection]) -> Selected {
    let definition = node.definition();
    let field = schema.field(definition.item);
    Selected::Field {
        arguments: arguments(node.arguments()),
        directives: directives(node.directives()),
        parent_type: field.parent_type.map(|t| schema.get_type_name(t).lookup()),
        name: field.name.item.lookup(),
        alias: node.alias().map(|alias| alias.item.lookup()),
        r#type: type_reference(schema, &field.type_),
        location: definition.location,
        selections: selections(schema, children),
    }
}

fn selections(schema: &SDLSchema, nodes: &[Selection]) -> Vec<Selected> {
    nodes
        .iter()
        .map(|selection| match selection {
            Selection::ScalarField(node) => field(schema, node.as_ref(), &[]),
            Selection::LinkedField(node) => field(schema, node.as_ref(), &node.selections),
            Selection::InlineFragment(node) => Selected::InlineFragment {
                directives: directives(&node.directives),
                type_condition: node
                    .type_condition
                    .map(|t| schema.get_type_name(t).lookup()),
                location: node.spread_location,
                selections: selections(schema, &node.selections),
            },
            Selection::FragmentSpread(node) => Selected::FragmentSpread {
                arguments: arguments(&node.arguments),
                directives: directives(&node.directives),
                name: node.fragment.item.to_string(),
                location: node.fragment.location,
            },
            Selection::Condition(node) => Selected::Condition {
                condition: match &node.value {
                    ConditionValue::Constant(b) => json!(b),
                    ConditionValue::Variable(v) => json!(v.name.item.0.lookup()),
                },
                passing_value: node.passing_value,
                location: node.location,
                selections: selections(schema, &node.selections),
            },
        })
        .collect()
}
