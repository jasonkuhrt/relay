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
});
