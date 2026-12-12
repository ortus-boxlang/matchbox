//! `variables.name( args )` calls a function stored in the `variables` scope, and the scope answers the struct member
//! functions (`variables.keyExists( "a" )`, `variables.count()` and the rest) like BoxLang.

use std::{fs, path::PathBuf, process::Command};

/// Creates a fresh project directory under the temp dir with the given `(file name, body)` files.
fn project(files: &[(&str, &str)]) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "matchbox-variables-call-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    fs::create_dir_all(&dir).unwrap();
    for (name, body) in files {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    dir
}

/// Runs the `matchbox` binary on `file` inside `dir`; returns (success, stdout, stderr).
fn run(dir: &PathBuf, file: &str) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_matchbox")).current_dir(dir).arg(file).output().unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn a_script_calls_a_function_stored_in_variables() {
    let dir = project(&[(
        "main.bxs",
        r#"variables.add = function( a, b ) { return a + b; };
        println( "sum=" & variables.add( 1, 2 ) );
        named = function( x, y = 5 ) { return x * y; };
        println( "named=" & variables.named( 4 ) );"#,
    )]);
    let (ok, out, err) = run(&dir, "main.bxs");
    assert!(ok, "{err}");
    assert!(out.contains("sum=3") && out.contains("named=20"), "{out}");
}

#[test]
fn a_class_calls_a_function_stored_in_its_variables_scope() {
    let dir = project(&[
        (
            "models/Holder.bx",
            r#"class Holder {
                function init() {
                    variables.callback = function( x ) { return x * 2; };
                    variables.suffix = "!";
                    return this;
                }
                function run( n ) { return variables.callback( n ) & variables.suffix; }
            }"#,
        ),
        ("main.bxs", r#"h = new models.Holder(); println( "run=" & h.run( 21 ) );"#),
    ]);
    let (ok, out, err) = run(&dir, "main.bxs");
    assert!(ok, "{err}");
    assert!(out.contains("run=42!"), "{out}");
}

#[test]
fn calling_something_that_is_not_in_variables_is_still_an_error() {
    let dir = project(&[("main.bxs", "variables.notThere( 1 );")]);
    let (ok, _out, err) = run(&dir, "main.bxs");
    assert!(!ok);
    assert!(err.to_lowercase().contains("notthere"), "{err}");
}

/// What BoxLang 1.20 prints for [`HOLDER`]'s `run()`; record it with the `boxlang` runner on the same two files.
const HOLDER_EXPECTED: &str = "keyExists=true|keyExistsCase=true|keyExistsMissing=false|get=1|count=true|isEmpty=false|keyList=true|insert=3|delete=false|append=4|each=alpha,beta|filter=1|index=1|indexSet=5|isStruct=true|this=threw";

/// A class that uses the struct member functions on its own `variables` scope.
const HOLDER: &str = r#"class Holder {
    function init() {
        variables.alpha = 1;
        variables.Beta = "two";
        return this;
    }
    function run() {
        var out = [];
        out.append( "keyExists=" & variables.keyExists( "alpha" ) );
        out.append( "keyExistsCase=" & variables.keyExists( "BETA" ) );
        out.append( "keyExistsMissing=" & variables.keyExists( "nope" ) );
        out.append( "get=" & variables.get( "alpha" ) );
        out.append( "count=" & ( variables.count() >= 2 ) );
        out.append( "isEmpty=" & variables.isEmpty() );
        out.append( "keyList=" & ( listFindNoCase( variables.keyList(), "beta" ) > 0 ) );
        variables.insert( "gamma", 3 );
        out.append( "insert=" & variables.gamma );
        variables.delete( "gamma" );
        out.append( "delete=" & variables.keyExists( "gamma" ) );
        variables.append( { delta : 4 } );
        out.append( "append=" & variables.delta );
        var seen = [];
        variables.each( ( k, v ) => { if ( k == "alpha" || k == "beta" ) { seen.append( lcase( k ) ); } } );
        seen.sort( "text" );
        out.append( "each=" & seen.toList() );
        out.append( "filter=" & variables.filter( ( k, v ) => k == "alpha" ).len() );
        out.append( "index=" & variables[ "alpha" ] );
        variables[ "eps" ] = 5;
        out.append( "indexSet=" & variables.eps );
        out.append( "isStruct=" & isStruct( variables ) );
        this.p = 1;
        try { this.keyExists( "p" ); out.append( "this=answered" ); } catch ( any e ) { out.append( "this=threw" ); }
        return out.toList( "|" );
    }
}
"#;

#[test]
fn a_class_variables_scope_answers_the_struct_member_functions() {
    let dir = project(&[
        ("models/Holder.bx", HOLDER),
        ("main.bxs", r#"println( new models.Holder().run() );"#),
    ]);
    let (ok, out, err) = run(&dir, "main.bxs");
    assert!(ok, "{err}");
    assert_eq!(out.trim(), HOLDER_EXPECTED);
}

#[test]
fn the_script_variables_scope_answers_the_struct_member_functions() {
    let dir = project(&[(
        "main.bxs",
        r#"alpha = 1;
        println( "keyExists=" & variables.keyExists( "alpha" ) );
        println( "builtinsAreNotVariables=" & variables.keyExists( "len" ) );
        println( "listed=" & ( variables.keyArray().findNoCase( "alpha" ) > 0 ) & "," & ( variables.keyArray().findNoCase( "len" ) > 0 ) );
        variables.delete( "alpha" );
        println( "afterDelete=" & isDefined( "alpha" ) );"#,
    )]);
    let (ok, out, err) = run(&dir, "main.bxs");
    assert!(ok, "{err}");
    assert!(out.contains("keyExists=true") && out.contains("builtinsAreNotVariables=false"), "{out}");
    assert!(out.contains("listed=true,false") && out.contains("afterDelete=false"), "{out}");
}
