/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use std::collections::HashSet;

use common::Diagnostic;
use common::PerfLogEvent;
use common::sync::ParallelIterator;
use dependency_analyzer::ExecutableDefinitionNameSet;
use dependency_analyzer::get_reachable_ir;
use fnv::FnvHashMap;
use graphql_ir::ExecutableDefinitionName;
use graphql_ir::FragmentDefinitionName;
use graphql_ir::OperationDefinitionName;
use graphql_syntax::ExecutableDefinition;
use graphql_text_printer::print_executable_definition_ast;
use md5::Digest;
use md5::Md5;
use rayon::prelude::*;
use relay_transforms::annotate_resolver_root_fragments;
use schema::SDLSchema;

use super::BuildMode;
use super::ProjectAsts;
use crate::config::ProjectConfig;

pub struct BuildIRResult {
    pub ir: Vec<graphql_ir::ExecutableDefinition>,
    pub source_hashes: SourceHashes,
}

/// Map fragments and queries definition names to the md5 of they printed source
pub struct SourceHashes(FnvHashMap<ExecutableDefinitionName, String>);

impl SourceHashes {
    pub fn from_definitions(definitions: &[ExecutableDefinition]) -> Self {
        let hash_one = |ast: &ExecutableDefinition| {
            let name = ast.name()?;
            let key = match ast {
                ExecutableDefinition::Operation(_) => OperationDefinitionName(name).into(),
                ExecutableDefinition::Fragment(_) => FragmentDefinitionName(name).into(),
            };
            Some((key, md5(&print_executable_definition_ast(ast))))
        };
        let source_hashes: FnvHashMap<_, _> = if definitions.len() > 500 {
            definitions.par_iter().filter_map(hash_one).collect()
        } else {
            definitions.iter().filter_map(hash_one).collect()
        };
        Self(source_hashes)
    }

    pub fn get(&self, k: &ExecutableDefinitionName) -> Option<&String> {
        self.0.get(k)
    }
}

pub fn build_ir(
    project_config: &ProjectConfig,
    project_asts: ProjectAsts,
    schema: &SDLSchema,
    build_mode: BuildMode,
    log_event: &impl PerfLogEvent,
) -> Result<BuildIRResult, Vec<Diagnostic>> {
    let asts = project_asts.definitions;
    let source_hashes = SourceHashes::from_definitions(&asts);
    let mut ir = graphql_ir::build_ir_in_relay_mode(schema, &asts, &project_config.feature_flags)?;
    if project_config.resolvers_schema_module.is_some() {
        ir = annotate_resolver_root_fragments(schema, ir);
    }
    let schema_changes = match build_mode {
        BuildMode::Incremental => HashSet::default(),
        BuildMode::IncrementalWithSchemaChanges(changes) => changes,
        BuildMode::Full => {
            return Ok(BuildIRResult { ir, source_hashes });
        }
    };
    let affected_ir = if project_config.typegen_config.no_future_proof_abstract_types {
        let mut affected_ir = get_reachable_ir(
            ir.clone(),
            project_asts.base_definition_names.clone(),
            project_asts.changed_names,
            schema,
            schema_changes,
            log_event,
        );
        include_abstract_fragment_spreads(
            &mut affected_ir,
            &ir,
            &project_asts.base_definition_names,
            schema,
            log_event,
        );
        affected_ir
    } else {
        get_reachable_ir(
            ir,
            project_asts.base_definition_names,
            project_asts.changed_names,
            schema,
            schema_changes,
            log_event,
        )
    };
    Ok(BuildIRResult {
        ir: affected_ir,
        source_hashes,
    })
}

/// The types generated for a fragment on a union or interface depend on every
/// place it is spread, so an incremental build needs the definitions that lead
/// to those spreads too.
fn include_abstract_fragment_spreads(
    affected_ir: &mut Vec<graphql_ir::ExecutableDefinition>,
    ir: &[graphql_ir::ExecutableDefinition],
    base_definition_names: &ExecutableDefinitionNameSet,
    schema: &SDLSchema,
    log_event: &impl PerfLogEvent,
) {
    let mut included_names: ExecutableDefinitionNameSet =
        affected_ir.iter().map(definition_name).collect();
    let mut pending_names = abstract_fragment_names(affected_ir);
    while !pending_names.is_empty() {
        let mut spreading_ir = get_reachable_ir(
            ir.to_vec(),
            base_definition_names.clone(),
            pending_names,
            schema,
            HashSet::default(),
            log_event,
        );
        spreading_ir.retain(|definition| included_names.insert(definition_name(definition)));
        pending_names = abstract_fragment_names(&spreading_ir);
        affected_ir.append(&mut spreading_ir);
    }
}

fn definition_name(definition: &graphql_ir::ExecutableDefinition) -> ExecutableDefinitionName {
    match definition {
        graphql_ir::ExecutableDefinition::Operation(operation) => operation.name.item.into(),
        graphql_ir::ExecutableDefinition::Fragment(fragment) => fragment.name.item.into(),
    }
}

fn abstract_fragment_names(
    definitions: &[graphql_ir::ExecutableDefinition],
) -> ExecutableDefinitionNameSet {
    definitions
        .iter()
        .filter(|definition| {
            matches!(
                definition,
                graphql_ir::ExecutableDefinition::Fragment(fragment)
                    if fragment.type_condition.is_abstract_type()
            )
        })
        .map(definition_name)
        .collect()
}

fn md5(data: &str) -> String {
    let mut md5 = Md5::new();
    md5.update(data);
    hex::encode(md5.finalize())
}
