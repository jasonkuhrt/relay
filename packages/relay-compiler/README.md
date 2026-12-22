# Relay compiler extensions

Give each generated network request to a JavaScript module before its first use. A client can bind codecs, record operation metadata or check that a persisted operation has a matching plan. The compiler knows where requests are created. The application decides what to do with them.

## Configure a project

Add these keys beside `language` in a Relay project. Each is optional.

```json
{
  "requestExtensions": ["#operations", "@example/telemetry"],
  "customScalarTypes": {
    "Instant": {"name": "Time", "path": "example/time"}
  },
  "customScalarInputTypes": {
    "Instant": {"name": "TimeInput", "path": "example/time"}
  }
}
```

Each extension exports `initializeRequest`. For example, this module binds a generated, application-owned plan without modifying the request. A network adapter importing this module can look up a plan by the exact parameters object.

```ts
import type {RequestParameters} from 'relay-runtime';
import {plans, type Plan} from './plans';

const requests = new WeakMap<RequestParameters, Plan>();

export function initializeRequest(params: RequestParameters): void {
  if (params.id == null) return;
  const plan = plans.get(params.id);
  if (plan === undefined) {
    throw new Error('Missing operation plan for ' + params.name);
  }
  requests.set(params, plan);
}

export function planFor(params: RequestParameters) {
  return requests.get(params);
}
```

Generate plans from the final persisted operations and the schema. Include empty plans when absence is an error. The application owns the plan format and runtime interpretation.

## Contract

- Initializers run synchronously in configuration order at module evaluation, before registry publication or export. A thrown error stops initialization. Loading preload parameters and then the full operation invokes the modules for two distinct objects with the same operation ID. Use object identity for per-request state. Avoid subscriptions or registrations that accumulate by operation ID.
- Module specifiers resolve from the generated file. Package names and package imports such as `#operations` work with colocated artifacts. A relative path is relative to each generated file. A module must be available to every consuming environment, including tests. Keep dependencies acyclic and lightweight, especially on the preload path.
- The generated module uses ESM namespace imports or CommonJS `require`. Each module must expose a named function. The compiler never loads or runs application code during compilation. Empty names and duplicate specifiers fail configuration parsing.
- The hook applies to network queries, mutations and subscriptions including generated operations. Fragments, split operations, client-only requests and updatable queries have no network request to initialize. Hooks participate in the artifact signature. They do not change server documents or persistence IDs.
- `customScalarInputTypes` uses the same type syntax as `customScalarTypes`. It takes precedence for input positions, including lists, nested input objects and recursive references. All other scalar mappings keep their existing behavior. Reader data and the optimistic `$rawResponse` keep the output type. Use distinct exported names for different imported types in one artifact.
- Type mappings describe the caller's values. They do not install runtime conversions or evaluate GraphQL literals. Write literals and defaults in GraphQL wire form. Keep encoders, decoders and domain validation in the client. The upstream 21.0.1 restrictions on non-null operation variable defaults and literal nulls still apply.

## Types that hold only the current schema's cases

`noFutureProofAbstractTypes` is the counterpart of Relay's `noFutureProofEnums` for unions and interfaces. Both default to `false`. Enable them when the client is rebuilt with every schema change and the deploy process handles older clients. A type added to a union or interface then becomes a type error where a match misses it.

```json
{
  "noFutureProofEnums": true,
  "noFutureProofAbstractTypes": true
}
```

With `noFutureProofAbstractTypes` on, the generated types follow the object types possible in the current schema:

| Selection | Off | On |
| --- | --- | --- |
| A branch for every possible type | A further `__typename: "%other"` branch | Only the named branches |
| A branch for some possible types | A further `__typename: "%other"` branch | The same, since `"%other"` stands for the types without a branch |
| `... on Titled { title }` where every possible type implements `Titled` | `title?: string` | `title: string` |
| A fragment with `@alias` whose condition every possible type satisfies | Nullable | Non-null |
| A condition some possible types fail | Optional, or nullable with `@alias` | The same |
| An `@alias` inside an unaliased condition that some possible types fail | Nullable | The same |
| A server interface or union with `@alias`, on a type from a client schema extension | Nullable | The same, since the reader isn't told whether the type matches |
| A plural fragment on a union or interface, spread on a list that holds other types | A further `__typename: "%other"` branch | The same, since the reader reads the fragment for those records too |

`@skip` and `@include` keep a field optional and an alias nullable. The option changes generated types alone: runtime artifacts, server documents, persistence IDs, validation and `$rawResponse` types stay the same.

## Build-time extensions

A build driver can request a single versioned snapshot with `relay-compiler relay.config.json --extensionData <new-file>`. Give it a fresh path in a temporary directory and consume the file only after a successful exit. The driver loads the schema once, runs its extensions against the snapshot and emits their modules. The compiler never evaluates an extension from a config file. A full one-shot `--repersist` rebuilds a local persistence manifest from the current operations, removing retired IDs. Incremental builds retain unchanged entries. The snapshot option conflicts with `--watch` and `--validate` because a partial incremental build cannot describe a complete snapshot.

Version 1 has `{version: 1, projects: {default: {operations, fragments}}}` for a single project. Multi-project builds use each selected project name. Maps are keyed by definition or variable name. No snapshot is collected without the option.

| Fact | Meaning |
| --- | --- |
| `operations[name]` | `mode` (server, client or updatable), kind, artifactPath, isPreloadable, persisted ID (null if unavailable), location, directives, variables and selections |
| `variables` | Server definitions after transforms. Each has `type`, `location`, optional `provider` and optional `defaultValue`. A present null is an explicit default. Values use JSON wire form. |
| `readerVariables`, `normalizationVariables` | Independent inputs to the corresponding runtime artifacts, including inputs removed from server documents |
| `type` | Named type, `nonNull` for that named type, and `lists` containing outermost-first list non-null flags. For example, `[[Instant]!]` has `{name: "Instant", nonNull: false, lists: [false, true]}`. |
| `selections` | Server selections for network operations, reader selections for client and updatable operations. Fields carry names, aliases, parent and result types, arguments and directives. Branches and spreads keep their type or variable condition. A field's children are present for linked fields. |
| `fragments[name]` | Server fragment type condition, location and selections. Follow fragment spreads by their compiled names. |
| `location` | Relay source key and half-open byte span. Embedded spans are relative to the indexed GraphQL source inside the file. Generated locations have no source file. |

Use the final operation ID to associate the emitted module's data with request parameters. Keep the persistence manifest for transport. Argument entries have a location and a value tagged `Literal`, `Variable`, `Object` or `List`. Constants, including complete objects and lists, are JSON literals. Mixed objects retain named fields and their locations. Lists keep their item order. Directives retain ordered applications and named arguments. Internal compiler annotations stay private.

For diagnostics, map an embedded location's zero-based index to the corresponding extracted GraphQL source in that file. Add the byte offset of the start of its content to the span endpoints before converting UTF-8 offsets to the editor's line and character convention. A standalone span is already file-relative. For generated locations, report the enclosing operation name.

## Verify and maintain

The branch `compiler-extensions/21.0.1` is based on the official `v21.0.1` tag. For a new Relay line, start from its tagged compiler and replay the extension commits after checking upstream's request generation, typegen and preload registration. Keep fixes submitted upstream independent. Remove fork changes when the upstream release supplies equivalent behavior, as verified by the fixtures and runtime test.

Use the upstream Rust toolchain pinned in `compiler/rust-toolchain.toml` and Yarn Classic. Run these commands from the repository root.

```sh
yarn install --frozen-lockfile
(cd compiler && cargo build --locked -p relay && cargo test --locked)
node scripts/test-request-extensions.mjs compiler/target/debug/relay
```

The integration fixtures exercise TypeScript, Flow and CommonJS. The runtime test compiles a persisted preload, checks empty configuration for byte parity, and observes initialization using the built Relay registry. Run with a different binary by replacing the last argument.

On pushes to `compiler-extensions/*`, CI assembles the upstream platform binaries, exercises the unpacked tarball and uploads the private npm package and its SHA-256 checksum in the `relay-compiler-<commit>` artifact. No npm publication runs on this branch. Pin the exact tested archive and integrity in a consuming application. Use its compiler for generation, validation and editor tooling. Check the disabled configuration against the corresponding upstream build and compare persisted manifests before adoption.
