//! Resources: `resources/` next to the program and `--resources DIR` folders, read with
//! resourceRead / resourceReadBinary / resourceExists / resourceList; read from disk when run from
//! source and packed into a native binary (which then runs from any directory without them).

use std::{fs, path::PathBuf, process::Command};

fn project(files: &[(&str, &[u8])]) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "matchbox-resources-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    for (name, body) in files {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    dir
}

fn matchbox(dir: &PathBuf, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_matchbox")).current_dir(dir).args(args).output().unwrap();
    (output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
}

const PROGRAM: &str = r#"
    apps = jsonDeserialize( resourceRead( "catalog/apps.json" ) );
    println( "apps=" & apps.len() & " first=" & apps[1].id );
    png = resourceReadBinary( "pictures/dot.png" );
    println( "png=" & bytesLen( png ) & " binary=" & isBinary( png ) );
    println( "extra=" & resourceRead( "extra.txt" ) );
    println( "exists=" & resourceExists( "catalog/apps.json" ) & "," & resourceExists( "nope.txt" ) );
    println( "dir=" & resourceExists( "catalog" ) & "," & resourceExists( "CATALOG/Apps.JSON" ) );
    println( "all=" & resourceList( "", true, "path", "", "name", "file" ).toList( "," ) );
    println( "top=" & resourceList().toList( "," ) );
    println( "catalog=" & resourceList( "catalog" ).toList( "," ) );
    try { resourceRead( "missing.json" ); } catch ( any e ) { println( "missing=" & e.message ); }
"#;

/// 0..=255 so a binary read is checked byte for byte
fn picture() -> Vec<u8> {
    (0..=255u8).collect()
}

fn app() -> PathBuf {
    let png = picture();
    project(&[
        ("src/main.bxs", PROGRAM.as_bytes()),
        ("src/resources/catalog/apps.json", br#"[{"id":"git"},{"id":"neovim"}]"#),
        ("src/resources/pictures/dot.png", &png),
        ("more/extra.txt", b"from a --resources folder"),
    ])
}

fn check(out: &str) {
    assert!(out.contains("apps=2 first=git"), "{out}");
    assert!(out.contains("png=256 binary=true"), "{out}");
    assert!(out.contains("extra=from a --resources folder"), "{out}");
    assert!(out.contains("exists=true,false"), "{out}");
    assert!(out.contains("dir=true,true"), "{out}");
    assert!(out.contains("all=catalog/apps.json,pictures/dot.png,extra.txt\n"), "{out}");
    assert!(out.contains("top=catalog,extra.txt,pictures"), "{out}");
    assert!(out.contains("catalog=catalog/apps.json\n"), "{out}");
    assert!(out.contains("missing=Resource missing.json not found"), "{out}");
}

#[test]
fn run_from_source_reads_the_folders() {
    let dir = app();
    let (ok, out, err) = matchbox(&dir, &["--resources", "more", "src/main.bxs"]);
    assert!(ok, "{err}");
    check(&out);
}

#[test]
fn a_native_binary_carries_its_resources() {
    let dir = app();
    let exe = dir.join("app");
    let (ok, _, err) = matchbox(&dir, &["--resources", "more", "--target", "native", "--output", exe.to_str().unwrap(), "src/main.bxs"]);
    assert!(ok, "{err}");
    // the folders are gone: the binary must serve the files itself
    fs::remove_dir_all(dir.join("src/resources")).unwrap();
    fs::remove_dir_all(dir.join("more")).unwrap();
    let elsewhere = std::env::temp_dir();
    let output = Command::new(&exe).current_dir(&elsewhere).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let out = String::from_utf8_lossy(&output.stdout);
    check(&out);
    // packed raw, once: the picture's 256 bytes appear as they are
    let bytes = fs::read(&exe).unwrap();
    assert!(bytes.windows(256).any(|w| w == picture().as_slice()));
}

#[test]
fn file_write_of_binary_writes_the_bytes() {
    let png = picture();
    let dir = project(&[
        ("main.bxs", b"fileWrite( 'copy.png', resourceReadBinary( 'dot.png' ) );"),
        ("resources/dot.png", &png),
    ]);
    let (ok, _, err) = matchbox(&dir, &["main.bxs"]);
    assert!(ok, "{err}");
    assert_eq!(fs::read(dir.join("copy.png")).unwrap(), png);
}

#[test]
fn the_same_path_in_two_folders_is_an_error() {
    let dir = project(&[
        ("main.bxs", b"println( resourceRead( 'a.txt' ) );"),
        ("resources/a.txt", b"one"),
        ("other/a.txt", b"two"),
    ]);
    let (ok, _, err) = matchbox(&dir, &["--resources", "other", "main.bxs"]);
    assert!(!ok);
    assert!(err.contains("a.txt is in two folders"), "{err}");
    let (ok, _, err) = matchbox(&dir, &["--resources", "other", "--target", "native", "--output", "x", "main.bxs"]);
    assert!(!ok);
    assert!(err.contains("a.txt is in two folders"), "{err}");
}

#[test]
fn bad_paths_and_text_reads_of_binary_are_errors() {
    let dir = project(&[
        ("main.bxs", b"try { resourceRead( '../main.bxs' ); } catch ( any e ) { println( e.message ); } try { resourceRead( 'bin.dat' ); } catch ( any e ) { println( e.message ); }"),
        ("resources/bin.dat", &[0xff, 0xfe, 0x00]),
    ]);
    let (ok, out, err) = matchbox(&dir, &["main.bxs"]);
    assert!(ok, "{err}");
    assert!(out.contains("may not contain .."), "{out}");
    assert!(out.contains("not UTF-8 text; read it with resourceReadBinary()"), "{out}");
}

#[test]
fn a_program_without_resources_builds_as_before() {
    let dir = project(&[("main.bxs", b"println( 'plain' ); println( resourceExists( 'x' ) );")]);
    let exe = dir.join("app");
    let (ok, _, err) = matchbox(&dir, &["--target", "native", "--output", exe.to_str().unwrap(), "main.bxs"]);
    assert!(ok, "{err}");
    let output = Command::new(&exe).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "plain\nfalse\n");
    // Every native binary is an application bundle (it carries the scheduler code); without
    // resources the bundle holds no resource files.
    let bytes = fs::read(&exe).unwrap();
    let app = matchbox_vm::bundle::Application::from_executable(&bytes).unwrap();
    assert!(app.resources.files.is_empty(), "no resources: none are packed");
}

#[test]
fn a_missing_resources_folder_is_a_usage_error() {
    let dir = project(&[("main.bxs", b"println( 1 );")]);
    let (ok, _, err) = matchbox(&dir, &["--resources", "nope", "main.bxs"]);
    assert!(!ok);
    assert!(err.contains("--resources nope: not a folder"), "{err}");
}

/// A tree that exercises folders, mixed case, filters, sorts and the query.
fn listing_app() -> PathBuf {
    project(&[
        ("src/main.bxs", LISTING.as_bytes()),
        ("src/resources/Docs/Guide.md", b"# guide"),
        ("src/resources/Docs/api/Index.bxm", b"index"),
        ("src/resources/pages/home.bxm", b"aaaa"),
        ("src/resources/pages/about.bxm", b"bb"),
        ("src/resources/pages/sub/x.bxm", b"c"),
        ("src/resources/data.json", b"{}"),
        ("src/resources/latin1.txt", &[0x63, 0x61, 0x66, 0xe9]),
    ])
}

const LISTING: &str = r#"
    println( "level=" & resourceList( "docs" ).toList( "," ) );
    println( "names=" & resourceList( "pages", true, "name", "*.bxm" ).toList( "," ) );
    println( "dirs=" & resourceList( path = "", recurse = true, listInfo = "name", type = "dir" ).toList( "," ) );
    println( "closure=" & resourceList( "pages", true, "path", ( p ) -> p.endsWith( "x.bxm" ) ).toList( "," ) );
    println( "size=" & resourceList( "pages", true, "name", "*.bxm", "size desc" ).toList( "," ) );
    println( "globs=" & resourceList( "", true, "name", "*.json|*.md", "name", "file" ).toList( "," ) );
    println( "missing=" & resourceList( "nope", true ).len() & resourceList( "data.json" ).len() );
    q = resourceList( "pages", false, "query" );
    println( "query=" & q.recordCount & " " & q.columnList );
    println( "query-row=" & q.name[ 1 ] & "," & q.type[ 1 ] & "," & q.size[ 1 ] & "," & q.directory[ 1 ] & "," & q.attributes[ 1 ] );
    i = resourceInfo( "DOCS/guide.md" );
    println( "info=" & i.name & "," & i.path & "," & i.size & "," & i.type & "," & i.is_file & "," & i.is_directory );
    d = resourceInfo( "docs/API" );
    println( "dirinfo=" & d.path & "," & d.type & "," & d.size & "," & d.is_directory );
    println( "exists=" & resourceExists( "DOCS" ) & resourceExists( "docs/api/index.BXM" ) & resourceExists( "docs/nope" ) );
    println( "charset=" & ( resourceRead( "latin1.txt", "ISO-8859-1" ) == "caf" & chr( 233 ) ) & "," & ( resourceRead( path = "data.json", charset = "utf-8" ) == "{}" ) );
    try { resourceRead( "latin1.txt" ); } catch ( any e ) { println( "strict=" & ( findNoCase( "not UTF-8", e.message ) > 0 ) ); }
    try { resourceRead( "latin1.txt", "klingon" ); } catch ( any e ) { println( "unknown=" & ( findNoCase( "klingon", e.message ) > 0 ) ); }
    try { resourceRead( "docs" ); } catch ( any e ) { println( "folder=" & e.message ); }
    try { resourceInfo( "nope" ); } catch ( any e ) { println( "noinfo=" & ( findNoCase( "not found", e.message ) > 0 ) ); }
    println( "modified=" & isNull( i.lastModified ) );
"#;

const LISTING_EXPECTED: &str = "level=Docs/Guide.md,Docs/api
names=about.bxm,home.bxm,x.bxm
dirs=Docs,api,pages,sub
closure=pages/sub/x.bxm
size=home.bxm,about.bxm,x.bxm
globs=Guide.md,data.json
missing=00
query=3 name,size,type,dateLastModified,attributes,mode,directory
query-row=about.bxm,File,2,pages,R
info=Guide.md,Docs/Guide.md,7,File,true,false
dirinfo=Docs/api,Dir,0,true
exists=truetruefalse
charset=true,true
strict=true
unknown=true
folder=Resource Docs is a folder, not a file
noinfo=true
";

/// The program's lines, without the one that tells whether the file has a modification time.
fn without_modified(out: &str) -> String {
    out.lines().filter(|l| !l.starts_with("modified=")).map(|l| format!("{l}\n")).collect()
}

#[test]
fn listing_from_source_has_directory_list_semantics() {
    let dir = listing_app();
    let (ok, out, err) = matchbox(&dir, &["src/main.bxs"]);
    assert!(ok, "{err}");
    assert_eq!(without_modified(&out), LISTING_EXPECTED);
    assert!(out.contains("modified=false"), "a file read from a folder has a modification time: {out}");
}

#[test]
fn listing_from_a_native_binary_is_the_same() {
    let dir = listing_app();
    let exe = dir.join("app");
    let (ok, _, err) = matchbox(&dir, &["--target", "native", "--output", exe.to_str().unwrap(), "src/main.bxs"]);
    assert!(ok, "{err}");
    fs::remove_dir_all(dir.join("src/resources")).unwrap();
    let output = Command::new(&exe).current_dir(std::env::temp_dir()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let out = String::from_utf8_lossy(&output.stdout);
    assert_eq!(without_modified(&out), LISTING_EXPECTED);
    assert!(out.contains("modified=true"), "a packed file has no modification time: {out}");
}

#[test]
fn paths_that_differ_only_by_case_are_an_error() {
    let dir = project(&[
        ("main.bxs", b"println( resourceExists( 'a.txt' ) );"),
        ("resources/A.txt", b"one"),
        ("other/a.txt", b"two"),
    ]);
    let (ok, _, err) = matchbox(&dir, &["--resources", "other", "main.bxs"]);
    assert!(!ok);
    assert!(err.contains("differ only by case"), "{err}");
    let (ok, _, err) = matchbox(&dir, &["--resources", "other", "--target", "native", "--output", "x", "main.bxs"]);
    assert!(!ok);
    assert!(err.contains("differ only by case"), "{err}");
}

/// The folder of the link tests, `src/resources` of a program, with a symbolic link of every kind:
/// to a file, to a folder, back up to a folder being walked, to itself, to a folder and a file outside it,
/// and to nothing.
#[cfg(unix)]
fn links_app() -> PathBuf {
    use std::os::unix::fs::symlink;
    let dir = project(&[
        ("src/main.bxs", LINKS.as_bytes()),
        ("src/dirs.bxs", LINKS_DIRECTORY_LIST.as_bytes()),
        ("src/resources/a.txt", b"a\n"),
        ("src/resources/real/b.txt", b"b\n"),
        ("src/resources/real/sub/c.txt", b"c\n"),
        ("src/outside/o.txt", b"o\n"),
    ]);
    let resources = dir.join("src/resources");
    symlink("a.txt", resources.join("link_file.txt")).unwrap();
    symlink("real", resources.join("link_dir")).unwrap();
    symlink("..", resources.join("real/sub/loop")).unwrap();
    symlink("../outside", resources.join("out_dir")).unwrap();
    symlink("../outside/o.txt", resources.join("out_file.txt")).unwrap();
    symlink("missing", resources.join("dangling")).unwrap();
    symlink(".", resources.join("self")).unwrap();
    dir
}

/// The listing of `resourceList()` over the link folder.
#[cfg(unix)]
const LINKS: &str = r#"
    function names( list ) { return list.sort( "text" ).toList( "," ); }
    println( "files=" & names( resourceList( "", true, "path", "", "name", "file" ) ) );
    println( "dirs=" & names( resourceList( "", true, "path", "", "name", "dir" ) ) );
    println( "top=" & names( resourceList() ) );
    q = resourceList( "", true, "query", "", "name", "file" );
    sizes = "";
    for ( row in q ) { sizes &= row.name & ":" & row.size & ";"; }
    println( "sizes=" & sizes );
    println( "read=" & resourceRead( "link_file.txt" ).trim() & resourceRead( "out_file.txt" ).trim() );
    println( "link_dir=" & resourceExists( "link_dir" ) & resourceExists( "link_dir/b.txt" ) & resourceExists( "out_dir/o.txt" ) & resourceExists( "dangling" ) );
"#;

/// The same folder through `directoryList()`, a script that runs unchanged on BoxLang.
#[cfg(unix)]
const LINKS_DIRECTORY_LIST: &str = r#"
    base = getDirectoryFromPath( getCurrentTemplatePath() ) & "resources";
    function rel( paths ) {
        var out = [];
        for ( var p in paths ) { out.append( replace( p, base & "/", "" ) ); }
        return out.sort( "text" ).toList( "," );
    }
    println( "files=" & rel( directoryList( base, true, "path", "", "name", "file" ) ) );
    println( "dirs=" & rel( directoryList( base, true, "path", "", "name", "dir" ) ) );
    println( "top=" & rel( directoryList( base ) ) );
    println( "sizes=" & directoryList( base, true, "query", "", "name", "file" ).reduce( ( acc, row ) => acc & row.name & ":" & row.size & ";", "" ) );
"#;

/// What `directoryList( folder, true )` prints for the link folder on BoxLang 1.20 (recorded with `boxlang-1.20`, and
/// MatchBox's `directoryList()` prints the same). The files are the ones `resourceList()` must find; the folders are
/// there to show what it leaves out.
#[cfg(unix)]
const LINKS_BOXLANG_FILES: &str = "files=a.txt,link_file.txt,out_file.txt,real/b.txt,real/sub/c.txt";
/// The sizes of those files on BoxLang 1.20: a link to a file has the size of its target.
#[cfg(unix)]
const LINKS_BOXLANG_SIZES: &str = "sizes=a.txt:2;b.txt:2;c.txt:2;link_file.txt:2;out_file.txt:2;";

/// The lines of `out` that start with `prefix`.
#[cfg(unix)]
fn line<'a>(out: &'a str, prefix: &str) -> &'a str {
    out.lines().find(|l| l.starts_with(prefix)).unwrap_or_else(|| panic!("no {prefix} line in {out}"))
}

/// `resourceList()` finds the files `directoryList()` finds, with its `followLinks = false` default: a link to a
/// file is a file (even one outside the folder), a link to a folder (inside, outside, back up the tree or to itself)
/// is not walked into, a link to nothing is not a file.
#[cfg(unix)]
#[test]
fn resource_list_follows_links_like_directory_list() {
    let dir = links_app();
    let (ok, directory_list, err) = matchbox(&dir, &["src/dirs.bxs"]);
    assert!(ok, "{err}");
    // the oracle: BoxLang 1.20 prints these two lines for directoryList() on this tree
    assert_eq!(line(&directory_list, "files="), LINKS_BOXLANG_FILES);
    assert_eq!(line(&directory_list, "sizes="), LINKS_BOXLANG_SIZES);

    let (ok, out, err) = matchbox(&dir, &["src/main.bxs"]);
    assert!(ok, "{err}");
    assert_eq!(line(&out, "files="), LINKS_BOXLANG_FILES, "the same files as directoryList()");
    assert_eq!(line(&out, "sizes="), LINKS_BOXLANG_SIZES, "with the size of the target");
    // BoxLang lists the linked folders as empty folders; a resource folder is only the files under it, so they are not there
    assert_eq!(line(&out, "dirs="), "dirs=real,real/sub");
    assert_eq!(line(&out, "top="), "top=a.txt,link_file.txt,out_file.txt,real");
    assert_eq!(line(&out, "read="), "read=ao", "a link to a file reads as the file, one outside the folder too");
    assert_eq!(line(&out, "link_dir="), "link_dir=falsefalsefalsefalse");
}

/// A native build packs the same files the source run lists: nothing from a linked folder, nothing from outside.
#[cfg(unix)]
#[test]
fn a_native_binary_packs_what_directory_list_finds() {
    let dir = links_app();
    let exe = dir.join("app");
    let (ok, _, err) = matchbox(&dir, &["--target", "native", "--output", exe.to_str().unwrap(), "src/main.bxs"]);
    assert!(ok, "{err}");
    let app = matchbox_vm::bundle::Application::from_executable(&fs::read(&exe).unwrap()).unwrap();
    let packed: Vec<&str> = app.resources.files.keys().map(String::as_str).collect();
    assert_eq!(packed, ["a.txt", "link_file.txt", "out_file.txt", "real/b.txt", "real/sub/c.txt"]);
    // the folders are gone: the binary serves the files itself, and lists them the same
    fs::remove_dir_all(dir.join("src")).unwrap();
    let output = Command::new(&exe).current_dir(std::env::temp_dir()).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let out = String::from_utf8_lossy(&output.stdout);
    assert_eq!(line(&out, "files="), LINKS_BOXLANG_FILES);
    assert_eq!(line(&out, "dirs="), "dirs=real,real/sub");
}
