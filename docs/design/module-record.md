# Module record

`getModuleList()` values, `getModuleInfo(name)` and `moduleRecord.asStruct()` return the same struct. Its keys and value types match BoxLang 1.20's `ModuleRecord`, so code that reads a BoxLang module record reads a MatchBox one. Keys keep BoxLang's spelling (`Id`, `webURL`); lookups stay case-insensitive. An unknown module gives an empty struct.

## Fields shared with BoxLang

| Key | Type | Value |
| --- | --- | --- |
| `Id` | string | A random UUID, fixed for the life of the record. |
| `name` | string | Module name. (A `Key` in BoxLang.) |
| `version`, `author`, `description`, `webURL` | string | From the descriptor (`this.version` and so on); `version` defaults to `1.0.0`, the rest to an empty string. |
| `enabled` | boolean | `true` for a loaded module. |
| `activated` | boolean | `false` until the module has loaded; false again after it unloads. |
| `registeredOn` | date | When the record was created. Null after the module unloads. |
| `registrationTime` | number | Milliseconds registration took, 0 until it ends. |
| `activatedOn` | date or null | When the module finished loading; null while not active. |
| `activationTime` | number | Milliseconds activation took, 0 until it ends. |
| `physicalPath` | string | The module folder. |
| `invocationPath` | string | `bxModules.<name>`. |
| `mapping`, `publicMapping` | struct | `{name, path, external}`. |
| `dependencies` | array | Module names this module needs. |
| `parentModule` | string or null | The parent of a nested module. |
| `nestedModules` | array | Names of nested modules. |
| `settings` | struct | The live merged settings. |
| `bifs`, `components` | array | Registered aliases. |
| `memberMethods` | array | `{name, type, objectArgument}` per member method. |
| `interceptors`, `customInterceptionPoints` | array | The descriptor's own arrays. |

## Present for parity, with stand-in values

The JVM has no counterpart in MatchBox, so these exist only so the key set matches.

| Key | Type | Value |
| --- | --- | --- |
| `classLoader` | null | BoxLang holds the module's `DynamicClassLoader`. |
| `jarModule` | boolean | Always `false`. |
| `jdbcDrivers` | array | Always empty; drivers are not registered per module. |

## MatchBox additions

| Key | Type | Value |
| --- | --- | --- |
| `runtime` | struct | `{name: "matchbox", version}` of the runtime that produced the record. |
| `path` | string | The module package folder (same as `physicalPath`). |
| `moduleConfig` | object | The descriptor instance. |
| `classProviders` | array | Class providers the module registered. |

## Parity test

`tests/module_record_parity/record_shape.bxs` prints each key with a type name. Run it on BoxLang 1.20 (it reads the bundled `docbox` module) and on MatchBox with a module named `module`; `tests/native_plugin_tests.rs` holds the BoxLang output and fails if a key is missing or has another type.
