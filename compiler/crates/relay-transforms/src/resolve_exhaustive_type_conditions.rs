/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use std::collections::HashSet;
use std::mem::replace;
use std::sync::Arc;

use graphql_ir::Condition;
use graphql_ir::Directive;
use graphql_ir::FragmentDefinition;
use graphql_ir::InlineFragment;
use graphql_ir::LinkedField;
use graphql_ir::OperationDefinition;
use graphql_ir::Program;
use graphql_ir::Selection;
use graphql_ir::Transformed;
use graphql_ir::Transformer;
use schema::ObjectID;
use schema::Schema;

use crate::FragmentAliasMetadata;

/// Resolves the type conditions that every object type possible at their
/// position satisfies in the current schema. An abstract condition is removed,
/// so its selections are no longer conditional, and an aliased fragment becomes
/// non-nullable.
///
/// A union is not a subtype of an interface in GraphQL, even when each of its
/// members implements that interface, because a member added later might not.
/// The result is therefore only valid for a client that is rebuilt whenever its
/// schema changes. It must only feed type generation: the reader still needs
/// the original conditions.
pub fn resolve_exhaustive_type_conditions(program: &Program) -> Program {
    let mut transform = ResolveExhaustiveTypeConditions {
        program,
        possible_objects: Default::default(),
        within_condition: false,
    };
    transform
        .transform_program(program)
        .replace_or_else(|| program.clone())
}

struct ResolveExhaustiveTypeConditions<'program> {
    program: &'program Program,
    /// The object types a record can have at the current position.
    possible_objects: HashSet<ObjectID>,
    /// Whether `@skip` or `@include` applies since the last field or alias.
    within_condition: bool,
}

impl Transformer<'_> for ResolveExhaustiveTypeConditions<'_> {
    const NAME: &'static str = "ResolveExhaustiveTypeConditions";
    const VISIT_ARGUMENTS: bool = false;
    const VISIT_DIRECTIVES: bool = false;

    fn transform_operation(
        &mut self,
        operation: &OperationDefinition,
    ) -> Transformed<OperationDefinition> {
        self.possible_objects = self.program.schema.possible_objects(operation.type_);
        self.default_transform_operation(operation)
    }

    fn transform_fragment(
        &mut self,
        fragment: &FragmentDefinition,
    ) -> Transformed<FragmentDefinition> {
        self.possible_objects = self
            .program
            .schema
            .possible_objects(fragment.type_condition);
        self.default_transform_fragment(fragment)
    }

    fn transform_linked_field(&mut self, field: &LinkedField) -> Transformed<Selection> {
        let field_type = self
            .program
            .schema
            .field(field.definition.item)
            .type_
            .inner();
        let parent_objects = replace(
            &mut self.possible_objects,
            self.program.schema.possible_objects(field_type),
        );
        let parent_condition = replace(&mut self.within_condition, false);

        let transformed = self.default_transform_linked_field(field);

        self.possible_objects = parent_objects;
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
        let matching_objects = match fragment.type_condition {
            Some(type_condition) => {
                let condition_objects = self.program.schema.possible_objects(type_condition);
                self.possible_objects
                    .intersection(&condition_objects)
                    .copied()
                    .collect()
            }
            None => self.possible_objects.clone(),
        };
        let always_matches =
            !matching_objects.is_empty() && matching_objects.len() == self.possible_objects.len();
        let alias_metadata = FragmentAliasMetadata::find(&fragment.directives);

        let parent_objects = replace(&mut self.possible_objects, matching_objects);
        let parent_condition = self.within_condition;
        if alias_metadata.is_some() {
            // The alias is what a condition makes nullable, not its selections.
            self.within_condition = false;
        }
        let selections = self.transform_selections(&fragment.selections);
        self.possible_objects = parent_objects;
        self.within_condition = parent_condition;

        let directives = alias_metadata
            .filter(|metadata| always_matches && !self.within_condition && !metadata.non_nullable)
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
