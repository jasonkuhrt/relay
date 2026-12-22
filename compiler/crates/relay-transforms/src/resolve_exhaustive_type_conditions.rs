/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use std::collections::HashMap;
use std::collections::HashSet;
use std::mem::replace;
use std::mem::take;
use std::sync::Arc;

use graphql_ir::Condition;
use graphql_ir::Directive;
use graphql_ir::FragmentDefinition;
use graphql_ir::FragmentDefinitionName;
use graphql_ir::FragmentSpread;
use graphql_ir::InlineFragment;
use graphql_ir::LinkedField;
use graphql_ir::OperationDefinition;
use graphql_ir::Program;
use graphql_ir::Selection;
use graphql_ir::Transformed;
use graphql_ir::Transformer;
use graphql_ir::Visitor;
use graphql_ir::associated_data_impl;
use schema::ObjectID;
use schema::Schema;
use schema::Type;

use crate::FragmentAliasMetadata;

/// Marks a fragment on a union or interface that is also read for records of
/// other types. The reader doesn't skip an unaliased spread for a record the
/// fragment doesn't match, which a plural fragment allows on any list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReadForOtherTypesMetadata;
associated_data_impl!(ReadForOtherTypesMetadata);

/// Resolves the type conditions that every record the reader visits at their
/// position satisfies in the current schema. An abstract condition is removed,
/// so its selections are no longer conditional, and an aliased fragment becomes
/// non-nullable.
///
/// A union is not a subtype of an interface in GraphQL, even when each of its
/// members implements that interface, because a member added later might not.
/// The result is therefore only valid for a client that is rebuilt whenever its
/// schema changes. It must only feed type generation: the reader still needs
/// the original conditions.
///
/// The records a fragment is read for depend on where it is spread, so the
/// program must hold every spread of each fragment on an abstract type.
pub fn resolve_exhaustive_type_conditions(program: &Program) -> Program {
    let mut transform = ResolveExhaustiveTypeConditions {
        program,
        fragment_objects: visited_fragment_objects(program),
        visited_objects: Default::default(),
        unmatched_objects: Default::default(),
        within_condition: false,
    };
    transform
        .transform_program(program)
        .replace_or_else(|| program.clone())
}

/// The object types of the records each fragment is read for.
type FragmentObjects = HashMap<FragmentDefinitionName, HashSet<ObjectID>>;

fn visited_fragment_objects(program: &Program) -> FragmentObjects {
    let mut visitor = FragmentObjectsVisitor {
        program,
        fragment_objects: program
            .fragments()
            .map(|fragment| {
                (
                    fragment.name.item,
                    program.schema.possible_objects(fragment.type_condition),
                )
            })
            .collect(),
        visited_objects: Default::default(),
        pending: program
            .fragments()
            .map(|fragment| fragment.name.item)
            .collect(),
    };
    for operation in program.operations() {
        visitor.visit_operation(operation);
    }
    while let Some(name) = visitor.pending.pop() {
        if let Some(fragment) = program.fragment(name) {
            visitor.visit_fragment(fragment);
        }
    }
    visitor.fragment_objects
}

/// Collects the records that reach each unaliased spread. A fragment spread for
/// more types than before is visited again, since its own spreads are too.
struct FragmentObjectsVisitor<'program> {
    program: &'program Program,
    fragment_objects: FragmentObjects,
    visited_objects: HashSet<ObjectID>,
    pending: Vec<FragmentDefinitionName>,
}

impl Visitor for FragmentObjectsVisitor<'_> {
    const NAME: &'static str = "FragmentObjectsVisitor";
    const VISIT_ARGUMENTS: bool = false;
    const VISIT_DIRECTIVES: bool = false;

    fn visit_operation(&mut self, operation: &OperationDefinition) {
        self.visited_objects = self.program.schema.possible_objects(operation.type_);
        self.default_visit_operation(operation);
    }

    fn visit_fragment(&mut self, fragment: &FragmentDefinition) {
        self.visited_objects = self.fragment_objects[&fragment.name.item].clone();
        self.default_visit_fragment(fragment);
    }

    fn visit_linked_field(&mut self, field: &LinkedField) {
        let parent_objects = replace(
            &mut self.visited_objects,
            linked_field_objects(self.program, field),
        );
        self.default_visit_linked_field(field);
        self.visited_objects = parent_objects;
    }

    fn visit_inline_fragment(&mut self, fragment: &InlineFragment) {
        let within_objects = within_inline_fragment(self.program, &self.visited_objects, fragment);
        let parent_objects = replace(&mut self.visited_objects, within_objects);
        self.default_visit_inline_fragment(fragment);
        self.visited_objects = parent_objects;
    }

    fn visit_fragment_spread(&mut self, spread: &FragmentSpread) {
        let name = spread.fragment.item;
        let objects = self.fragment_objects.entry(name).or_default();
        let known_count = objects.len();
        objects.extend(&self.visited_objects);
        if objects.len() > known_count {
            self.pending.push(name);
        }
    }
}

fn linked_field_objects(program: &Program, field: &LinkedField) -> HashSet<ObjectID> {
    let field_type = program.schema.field(field.definition.item).type_.inner();
    program.schema.possible_objects(field_type)
}

fn matching_objects(
    program: &Program,
    visited_objects: &HashSet<ObjectID>,
    type_condition: Option<Type>,
) -> HashSet<ObjectID> {
    match type_condition {
        Some(type_condition) => visited_objects
            .intersection(&program.schema.possible_objects(type_condition))
            .copied()
            .collect(),
        None => visited_objects.clone(),
    }
}

/// The records whose selections the reader visits within an inline fragment. It
/// skips a record that fails a concrete condition or an aliased fragment, but
/// still reads the selections of one that fails any other abstract condition.
fn within_inline_fragment(
    program: &Program,
    visited_objects: &HashSet<ObjectID>,
    fragment: &InlineFragment,
) -> HashSet<ObjectID> {
    if is_unaliased_abstract(fragment) {
        visited_objects.clone()
    } else {
        matching_objects(program, visited_objects, fragment.type_condition)
    }
}

fn is_unaliased_abstract(fragment: &InlineFragment) -> bool {
    FragmentAliasMetadata::find(&fragment.directives).is_none()
        && fragment
            .type_condition
            .is_some_and(|type_condition| type_condition.is_abstract_type())
}

struct ResolveExhaustiveTypeConditions<'program> {
    program: &'program Program,
    fragment_objects: FragmentObjects,
    /// The object types of the records the reader visits at the current position.
    visited_objects: HashSet<ObjectID>,
    /// The object types that fail an unaliased abstract condition around the
    /// current position, since the last field or alias.
    unmatched_objects: HashSet<ObjectID>,
    /// Whether `@skip` or `@include` applies since the last field or alias.
    within_condition: bool,
}

impl ResolveExhaustiveTypeConditions<'_> {
    /// Whether the reader can tell that these records satisfy the condition. It
    /// learns which client types implement a client abstract type from the
    /// artifact, and which server types implement a server one from the
    /// response. Neither covers a client type and a server abstract type.
    fn is_known_to_reader(
        &self,
        type_condition: Option<Type>,
        matching_objects: &HashSet<ObjectID>,
    ) -> bool {
        let schema = &self.program.schema;
        let is_server_abstract_type = match type_condition {
            Some(Type::Interface(id)) => !schema.interface(id).is_extension,
            Some(Type::Union(id)) => !schema.union(id).is_extension,
            _ => false,
        };
        !is_server_abstract_type
            || !matching_objects
                .iter()
                .any(|id| schema.object(*id).is_extension)
    }
}

impl Transformer<'_> for ResolveExhaustiveTypeConditions<'_> {
    const NAME: &'static str = "ResolveExhaustiveTypeConditions";
    const VISIT_ARGUMENTS: bool = false;
    const VISIT_DIRECTIVES: bool = false;

    fn transform_operation(
        &mut self,
        operation: &OperationDefinition,
    ) -> Transformed<OperationDefinition> {
        self.visited_objects = self.program.schema.possible_objects(operation.type_);
        self.default_transform_operation(operation)
    }

    fn transform_fragment(
        &mut self,
        fragment: &FragmentDefinition,
    ) -> Transformed<FragmentDefinition> {
        let type_condition = fragment.type_condition;
        self.visited_objects = self.fragment_objects[&fragment.name.item].clone();
        let is_read_for_other_types = type_condition.is_abstract_type()
            && !self
                .visited_objects
                .is_subset(&self.program.schema.possible_objects(type_condition));
        let transformed = self.default_transform_fragment(fragment);
        if !is_read_for_other_types {
            return transformed;
        }
        let mut marked = transformed.unwrap_or_else(|| fragment.clone());
        marked.directives.push(ReadForOtherTypesMetadata.into());
        Transformed::Replace(marked)
    }

    fn transform_linked_field(&mut self, field: &LinkedField) -> Transformed<Selection> {
        let parent_objects = replace(
            &mut self.visited_objects,
            linked_field_objects(self.program, field),
        );
        let parent_unmatched = take(&mut self.unmatched_objects);
        let parent_condition = replace(&mut self.within_condition, false);

        let transformed = self.default_transform_linked_field(field);

        self.visited_objects = parent_objects;
        self.unmatched_objects = parent_unmatched;
        self.within_condition = parent_condition;
        transformed
    }

    fn transform_condition(&mut self, condition: &Condition) -> Transformed<Selection> {
        let parent_condition = replace(&mut self.within_condition, true);
        let transformed = self.default_transform_condition(condition);
        self.within_condition = parent_condition;
        transformed
    }

    fn transform_inline_fragment(&mut self, fragment: &InlineFragment) -> Transformed<Selection> {
        let matching_objects =
            matching_objects(self.program, &self.visited_objects, fragment.type_condition);
        let always_matches =
            !matching_objects.is_empty() && matching_objects.len() == self.visited_objects.len();
        let is_known_to_reader =
            self.is_known_to_reader(fragment.type_condition, &matching_objects);
        let alias_metadata = FragmentAliasMetadata::find(&fragment.directives);
        let is_alias_always_present = always_matches
            && is_known_to_reader
            && !self.within_condition
            && self.unmatched_objects.is_disjoint(&self.visited_objects);

        let within_objects = within_inline_fragment(self.program, &self.visited_objects, fragment);
        let unmatched_objects = if alias_metadata.is_some() {
            Default::default()
        } else {
            &self.unmatched_objects | &(&within_objects - &matching_objects)
        };
        let parent_objects = replace(&mut self.visited_objects, within_objects);
        let parent_unmatched = replace(&mut self.unmatched_objects, unmatched_objects);
        let parent_condition = self.within_condition;
        if alias_metadata.is_some() {
            // The alias is what a condition makes nullable, not its selections.
            self.within_condition = false;
        }
        let selections = self.transform_selections(&fragment.selections);
        self.visited_objects = parent_objects;
        self.unmatched_objects = parent_unmatched;
        self.within_condition = parent_condition;

        let directives = alias_metadata
            .filter(|metadata| is_alias_always_present && !metadata.non_nullable)
            .map(|metadata| {
                let non_nullable_metadata: Directive = FragmentAliasMetadata {
                    non_nullable: true,
                    ..metadata.clone()
                }
                .into();
                fragment
                    .directives
                    .iter()
                    .map(|directive| {
                        if directive.name.item == FragmentAliasMetadata::directive_name() {
                            non_nullable_metadata.clone()
                        } else {
                            directive.clone()
                        }
                    })
                    .collect()
            });
        let is_condition_resolved = always_matches
            && fragment.directives.is_empty()
            && fragment
                .type_condition
                .is_some_and(|type_condition| type_condition.is_abstract_type());

        if selections.should_keep() && directives.is_none() && !is_condition_resolved {
            return Transformed::Keep;
        }
        Transformed::Replace(Selection::InlineFragment(Arc::new(InlineFragment {
            type_condition: if is_condition_resolved {
                None
            } else {
                fragment.type_condition
            },
            directives: directives.unwrap_or_else(|| fragment.directives.clone()),
            selections: selections.replace_or_else(|| fragment.selections.clone()),
            spread_location: fragment.spread_location,
        })))
    }
}
