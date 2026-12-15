# Application.bx

An `Application.bx` next to a script or class gives [MatchBox (RUST)](https://matchbox.boxlang.io) the same application settings and lifecycle that BoxLang on the JVM gives it. The reference is BoxLang 1.20. `tests/application_oracle` holds what BoxLang printed for each case below, and each case must print the same here, from source and as a native binary.

```boxlang
// Application.bx
class {
	this.name = "tui";
	this.mappings[ "/" ] = getDirectoryFromPath( getCurrentTemplatePath() ); // the application root
	this.datasource = "main";
	this.datasources = { main = { driver = "sqlite", database = "app.db" } };
}
```

Run `matchbox Launcher.bx a b` and the instance method `main( args )` of `Launcher.bx` runs inside this application. `matchbox --target native Launcher.bx` packs the application, its mappings and its classes into one binary.

## Settings

| Setting | Behavior |
| :--- | :--- |
| `this.name` | Sets `application.applicationName`, and lets `onApplicationStart` fire. Without a name no application starts, as on the JVM. |
| `this.mappings` | A struct literal, or `this.mappings[ "/x" ] = path`. A value is a path or `{ path, external }`. A relative path starts at the folder of the `Application.bx`. |
| `this.classPaths`, `this.customComponentPaths` | Folders searched for a class that no mapping finds (`new Zed()` finds `<folder>/Zed.bx`, `new sub.Deep()` finds `<folder>/sub/Deep.bx`). |
| `this.datasources` | Registered when the application starts and removed when it ends. |
| `this.datasource` | The datasource a query uses when it names none. A name, or a struct that defines one inline. |
| `this.caches`, `this.queryOptions`, `this.queryTransformers` | As the cache and query pages describe. |
| any other `this.*` | Kept, and returned by `getApplicationMetadata()`. |

`getApplicationMetadata()` returns BoxLang's defaults overlaid with the `this.*` values, plus `class` and `source`, the path of the `Application.bx`.

### Mapping order

A path is resolved as in [path resolution](design/path-resolution.md): the longest mapping name that starts the path, then the folder of the calling template, then the root mapping `/`. `this.mappings[ "/" ]` replaces the default root, which is the working folder. Application mappings override the ones in `boxlang.json`.

In a native binary the mappings and classes are fixed when the binary is built. Their paths are the absolute paths of the build machine, and `/` serves the packed templates.

## Lifecycle of a script run

`onApplicationStart` once, `onRequestStart( target )`, the script, `onRequestEnd()`, then `onError( exception, "" )` if the script failed (a `true` result means handled), and `onApplicationEnd( application )`. `onRequest` and `onMissingTemplate` are not used for scripts. The session hooks do not fire.

## What is different from the JVM

- `this.javaSettings` is stored and returned by `getApplicationMetadata()`, and does nothing (no JVM, no jars).
- `this.timezone` and `this.locale` are stored and returned, and do not change the default time zone or locale yet.
- An error thrown by `onApplicationStart` reaches `onError` here. On the JVM it ends the run without calling `onError`.
- The session scope and `this.sessionManagement` are not implemented, so `onSessionStart` and `onSessionEnd` never fire.
- `getCurrentTemplatePath()` inside the `Application.bx` returns the path of the running script, which is in the same folder.
- Nested defaults such as `queryOptions` and `XMLSettings` are empty structs in `getApplicationMetadata()`.
