'use strict';

const assert = require('node:assert/strict');
const React = require('react');
const TestRenderer = require('react-test-renderer');
const {RelayEnvironmentProvider, useMutation} = require('react-relay');
const {
  Environment,
  Network,
  Observable,
  RecordSource,
  Store,
} = require('relay-runtime');

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

const PingMutation = {
  fragment: {
    abstractKey: null,
    argumentDefinitions: [],
    kind: 'Fragment',
    metadata: null,
    name: 'PingMutation',
    selections: [
      {alias: null, args: null, kind: 'ScalarField', name: 'ping', storageKey: null},
    ],
    type: 'Mutation',
  },
  kind: 'Request',
  operation: {
    argumentDefinitions: [],
    kind: 'Operation',
    name: 'PingMutation',
    selections: [
      {alias: null, args: null, kind: 'ScalarField', name: 'ping', storageKey: null},
    ],
  },
  params: {
    cacheID: 'ping-mutation',
    id: null,
    metadata: {},
    name: 'PingMutation',
    operationKind: 'mutation',
    text: 'mutation PingMutation { ping }',
  },
};

function mount(fetchFn, commitMutationFn) {
  const environment = new Environment({
    network: Network.create(fetchFn),
    store: new Store(new RecordSource()),
  });
  let commit;
  let isInFlight;
  function Probe() {
    [commit, isInFlight] = useMutation(PingMutation, commitMutationFn);
    return null;
  }
  let renderer;
  TestRenderer.act(() => {
    renderer = TestRenderer.create(
      React.createElement(
        RelayEnvironmentProvider,
        {environment},
        React.createElement(Probe),
      ),
    );
  });
  return {
    commit: config => commit(config),
    isInFlight: () => isInFlight,
    unmount: () => TestRenderer.act(() => renderer.unmount()),
  };
}

const cases = [
  {
    name: 'two consecutive synchronous resolutions',
    run() {
      const app = mount(() =>
        Observable.create(sink => {
          sink.next({data: {ping: 'ok'}});
          sink.complete();
        }),
      );
      try {
        assert.equal(app.isInFlight(), false, 'initial');
        TestRenderer.act(() => {
          app.commit({variables: {}});
        });
        assert.equal(app.isInFlight(), false, 'after 1st sync mutation');
        TestRenderer.act(() => {
          app.commit({variables: {}});
        });
        assert.equal(app.isInFlight(), false, 'after 2nd sync mutation');
      } finally {
        app.unmount();
      }
    },
  },
  {
    name: 'synchronous resolution followed by async resolution',
    run() {
      let call = 0;
      let finishAsync;
      const app = mount(() => {
        call += 1;
        if (call === 1) {
          return Observable.create(sink => {
            sink.next({data: {ping: 'ok'}});
            sink.complete();
          });
        }
        return Observable.create(sink => {
          finishAsync = () => {
            sink.next({data: {ping: 'ok'}});
            sink.complete();
          };
        });
      });
      try {
        TestRenderer.act(() => {
          app.commit({variables: {}});
        });
        assert.equal(app.isInFlight(), false, 'after sync mutation');
        TestRenderer.act(() => {
          app.commit({variables: {}});
        });
        assert.equal(app.isInFlight(), true, 'while async mutation is in flight');
        TestRenderer.act(() => {
          finishAsync();
        });
        assert.equal(app.isInFlight(), false, 'after async mutation completes');
      } finally {
        app.unmount();
      }
    },
  },
  {
    name: 'synchronous error followed by async resolution',
    run() {
      let call = 0;
      let finishAsync;
      const app = mount(() => {
        call += 1;
        if (call === 1) {
          return Observable.create(sink => {
            sink.error(new Error('sync network error'));
          });
        }
        return Observable.create(sink => {
          finishAsync = () => {
            sink.next({data: {ping: 'ok'}});
            sink.complete();
          };
        });
      });
      try {
        TestRenderer.act(() => {
          app.commit({onError: () => {}, variables: {}});
        });
        assert.equal(app.isInFlight(), false, 'after sync error');
        TestRenderer.act(() => {
          app.commit({variables: {}});
        });
        assert.equal(app.isInFlight(), true, 'while async mutation is in flight');
        TestRenderer.act(() => {
          finishAsync();
        });
        assert.equal(app.isInFlight(), false, 'after async mutation completes');
      } finally {
        app.unmount();
      }
    },
  },
  {
    name: 'synchronous throw from commitMutationFn',
    run() {
      const boom = new Error('boom');
      const app = mount(
        () => {
          throw new Error('unused');
        },
        () => {
          throw boom;
        },
      );
      try {
        let caught;
        TestRenderer.act(() => {
          try {
            app.commit({variables: {}});
          } catch (error) {
            caught = error;
          }
        });
        assert.equal(caught, boom, 'rethrows');
        assert.equal(app.isInFlight(), false, 'after sync throw');
      } finally {
        app.unmount();
      }
    },
  },
];

let failed = 0;
for (const testCase of cases) {
  try {
    testCase.run();
    console.log(`PASS: ${testCase.name}`);
  } catch (error) {
    failed += 1;
    console.log(`FAIL: ${testCase.name} -> ${error.message}`);
  }
}
console.log(
  `react-relay=${require('react-relay/package.json').version} relay-runtime=${require('relay-runtime/package.json').version} passed=${cases.length - failed} failed=${failed}`,
);
if (failed > 0) {
  process.exitCode = 1;
}
