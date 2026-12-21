/**
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 *
 * @format
 */

import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import {createRequire} from 'node:module';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {test} from 'node:test';

const binary = resolve(process.argv[2] ?? 'compiler/target/debug/relay');

test('persisted requests are initialized before their first observer', t => {
  const root = mkdtempSync(join(tmpdir(), 'relay-extension-'));
  t.after(() => rmSync(root, {recursive: true, force: true}));
  const write = (file, data) => writeFileSync(join(root, file), data);
  const read = file => readFileSync(join(root, file), 'utf8');
  mkdirSync(join(root, 'src'));
  mkdirSync(join(root, 'node_modules'));
  symlinkSync(
    resolve('dist/relay-runtime'),
    join(root, 'node_modules/relay-runtime'),
    'junction',
  );
  write('schema.graphql', 'type Query { time: String }');
  write(
    'src/Time.js',
    'const query = graphql`query TimeQuery @preloadable { time }`;',
  );
  write('operations.json', '{}');
  write(
    'one.cjs',
    'exports.initializeRequest = params => { params.metadata.order = [1]; };',
  );
  write(
    'two.cjs',
    'exports.initializeRequest = params => { params.metadata.order.push(2); };',
  );
  const compile = (requestExtensions, ...args) => {
    write(
      'relay.config.json',
      JSON.stringify({
        language: 'javascript',
        eagerEsModules: false,
        src: 'src',
        schema: 'schema.graphql',
        persistConfig: {file: 'operations.json'},
        requestExtensions,
      }),
    );
    execFileSync(binary, ['relay.config.json', ...args], {
      cwd: root,
      stdio: 'pipe',
    });
  };
  compile();
  const request = 'src/__generated__/TimeQuery.graphql.js';
  const preload = 'src/__generated__/TimeQuery$parameters.js';
  const stock = [read(request), read(preload), read('operations.json')];
  compile([]);
  assert.deepEqual(
    [read(request), read(preload), read('operations.json')],
    stock,
  );
  const modules = ['../../one.cjs', '../../two.cjs'];
  compile(modules);
  compile(modules, '--validate');
  write(
    'operations.json',
    JSON.stringify({
      ...JSON.parse(stock[2]),
      obsolete: 'query Removed { absent }',
    }),
  );
  compile(modules, '--repersist');
  assert.equal(read('operations.json'), stock[2]);
  const require = createRequire(join(root, 'consumer.cjs'));
  const registry = require('relay-runtime').PreloadableQueryRegistry;
  const params = require('./' + preload).params;
  assert.deepEqual(params.metadata.order, [1, 2]);
  assert.equal(registry.get(params.id), undefined);
  let observed;
  const subscription = registry.onLoad(params.id, node => {
    observed = node.params.metadata.order?.slice();
  });
  t.after(() => {
    subscription.dispose();
    registry.clear();
  });
  const full = require('./' + request);
  assert.equal(full.params.id, params.id);
  assert.deepEqual(observed, [1, 2]);
  assert.notEqual(full.params, params);
  assert.throws(() => compile(['same', 'same']), /duplicate request extension/);
  assert.throws(() => compile([' ']), /module specifiers/);
  write(
    'relay.config.json',
    JSON.stringify({
      language: 'typescript',
      src: 'src',
      schema: 'schema.graphql',
      customScalarTypes: {Instant: {name: 'Date', path: 'one'}},
      customScalarInputTypes: {Instant: {name: 'Date', path: 'two'}},
    }),
  );
  assert.throws(
    () =>
      execFileSync(binary, ['relay.config.json'], {cwd: root, stdio: 'pipe'}),
    /distinct export names/,
  );
});

test('a build receives the final server variables and the independent reader and normalization inputs', t => {
  const root = mkdtempSync(join(tmpdir(), 'relay-data-'));
  t.after(() => rmSync(root, {recursive: true, force: true}));
  const write = (file, data) => writeFileSync(join(root, file), data);
  const read = file => JSON.parse(readFileSync(join(root, file), 'utf8'));
  const run = (...args) =>
    execFileSync(binary, ['relay.config.json', ...args], {
      cwd: root,
      stdio: 'pipe',
    });
  mkdirSync(join(root, 'src'));
  write(
    'schema.graphql',
    'directive @audit(reason: String) on QUERY | FIELD | VARIABLE_DEFINITION | FRAGMENT_DEFINITION\nscalar Instant\ninput Filter { at: Instant }\ntype Query { time(at: Instant, times: [[Instant]!], filter: Filter, label: String): Instant }',
  );
  write('client.graphql', 'extend type Query { local(text: String): String }');
  write(
    'src/Clock.js',
    `
    const query = graphql\`
      query ClockQuery($at: Instant = null @audit(reason: "variable"), $times: [[Instant]!], $filter: Filter = {at: "noon"}, $local: String) @audit(reason: "query") {
        result: time(at: $at, times: $times, filter: $filter) @audit(reason: "field")
        nested: time(at: "now", times: [[null, $at]], filter: {at:$at})
        local(text: $local)
        ...Clock_query
      }
    \`;
    const client = graphql\`query ClockClientQuery { local }\`;\n    const edit = graphql\`query ClockEditQuery @updatable { local }\`;\n    const fragment = graphql\`
      fragment Clock_query on Query @audit(reason: "fragment") @argumentDefinitions(label: {type: "String", provider: "./Locale.relayprovider"}) {
        fromProvider: time(label: $label)
      }
    \`;`,
  );
  write('operations.json', '{}');
  write(
    'relay.config.json',
    JSON.stringify({
      src: 'src',
      schema: 'schema.graphql',
      schemaExtensions: ['client.graphql'],
      language: 'javascript',
      persistConfig: {file: 'operations.json'},
    }),
  );
  run('--extensionData', 'first.json');
  run('--extensionData', 'second.json');
  assert.deepEqual(read('first.json'), read('second.json'));
  const {version, projects} = read('first.json');
  assert.equal(version, 1);
  const {operations, fragments} = projects.default;
  const op = operations.ClockQuery;
  assert.equal(op.kind, 'query');
  assert.equal(op.mode, 'server');
  assert.equal(op.isPreloadable, false);
  assert.match(op.artifactPath, /ClockQuery\.graphql\.js$/);
  assert.equal(operations.ClockClientQuery.mode, 'client');
  assert.equal(operations.ClockEditQuery.mode, 'updatable');
  assert.equal(op.directives[0].name, 'audit');
  assert.equal(
    op.variables.at.directives[0].arguments.reason.value.value,
    'variable',
  );
  const nested = op.selections.find(s => s.alias === 'nested');
  assert.equal(nested.arguments.at.value.value, 'now');
  assert.equal(nested.arguments.times.value.items[0].items[1].name, 'at');
  assert.equal(nested.arguments.filter.value.fields.at.value.name, 'at');
  assert.equal(op.id, Object.keys(read('operations.json'))[0]);
  assert.equal(op.location.source_location.index, 0);
  assert.equal(op.variables.at.defaultValue, null);
  assert.equal(Object.hasOwn(op.variables.times, 'defaultValue'), false);
  assert.deepEqual(op.variables.times.type, {
    name: 'Instant',
    nonNull: false,
    lists: [false, true],
  });
  assert.deepEqual(op.variables.filter.defaultValue, {at: 'noon'});
  assert.equal(op.variables.local, undefined);
  assert.ok(op.readerVariables.local);
  assert.ok(op.normalizationVariables.local);
  assert.ok(
    Object.values(op.normalizationVariables).some(
      v => v.provider === './Locale.relayprovider',
    ),
  );
  const field = op.selections.find(s => s.alias === 'result');
  assert.equal(field.name, 'time');
  assert.equal(field.directives[0].arguments.reason.value.value, 'field');
  assert.equal(field.arguments.at.value.kind, 'Variable');
  assert.equal(field.arguments.at.value.name, 'at');
  assert.ok(
    field.arguments.at.location.span.end >
      field.arguments.at.location.span.start,
  );
  assert.equal(Object.values(fragments)[0].directives[0].name, 'audit');
  assert.equal(field.parentType, 'Query');
  assert.equal(field.type.name, 'Instant');
  assert.ok(field.location.span.start < field.location.span.end);
  assert.ok(
    fragments[op.selections.find(s => s.kind === 'FragmentSpread').name],
  );
  assert.throws(
    () => run('--extensionData', 'first.json'),
    /Cannot write extension data/,
  );
  assert.throws(
    () => run('--extensionData', 'next.json', '--watch'),
    /cannot be used with/,
  );
});
