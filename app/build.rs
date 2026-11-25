use std::fmt::Write;
use std::path::Path;
use std::{env, fs};

#[path = "src/i18n/po.rs"]
#[allow(dead_code)]
mod po;

fn main() {
    // The binary has no font: src/main.rs loads the TTF files at run time,
    // and Slint draws the glyphs from them.
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles)
        .with_scale_factor(1.0);
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint build failed");

    translations();
    version();
}

/// Sets `KILN_VERSION`, the version shown in About: the output of
/// `git describe --tags` (`v0.1.0`, or `v0.1.0-11-gc94fe56` after the tag).
/// Without git or a tag (a source archive) it is the package version.
fn version() {
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    for path in ["HEAD", "packed-refs", "refs/tags"] {
        rerun_if_git_path_changed(path);
    }
    if let Some(head) = git(&["symbolic-ref", "-q", "HEAD"]) {
        rerun_if_git_path_changed(&head);
    }

    let full = git(&["describe", "--tags", "HEAD"]).unwrap_or(version);
    println!("cargo:rustc-env=KILN_VERSION={full}");
}

fn rerun_if_git_path_changed(path: &str) {
    if let Some(file) = git(&["rev-parse", "--git-path", path])
        && Path::new(&file).exists()
    {
        println!("cargo:rerun-if-changed={file}");
    }
}

/// Runs git and returns its trimmed output, or `None` when it fails.
fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!s.is_empty()).then_some(s)
}

/// Compiles `po/*.po` into `$OUT_DIR/i18n.rs`, the tables of `src/i18n/mod.rs`.
fn translations() {
    println!("cargo:rerun-if-changed=po");

    let mut files: Vec<_> = fs::read_dir("po")
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "po"))
        .collect();
    files.sort();

    let mut out = String::from("pub static LANGS: &[Lang] = &[\n");
    let mut fns = String::new();
    for (i, path) in files.iter().enumerate() {
        let code = path.file_stem().unwrap().to_str().expect("UTF-8 file name");
        let catalog = po::parse(&fs::read_to_string(path).expect("reading a .po file"))
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        check(path, &catalog);
        writeln!(
            fns,
            "#[allow(unused_parens, unused_variables)]\nfn plural_{i}(n: u64) -> u64 {{ {} }}",
            catalog.plural.rust()
        )
        .unwrap();
        writeln!(
            out,
            "    Lang {{ code: {code:?}, plural: plural_{i}, messages: &["
        )
        .unwrap();
        for m in &catalog.messages {
            writeln!(out, "        ({:?}, &{:?}),", m.id, m.forms).unwrap();
        }
        out.push_str("    ] },\n");
    }
    out.push_str("];\n");
    out.push_str(&fns);
    let dest = Path::new(&env::var("OUT_DIR").unwrap()).join("i18n.rs");
    fs::write(dest, out).expect("writing i18n.rs");
}

fn check(path: &Path, catalog: &po::Catalog) {
    let fail = |id: &str, why: String| panic!("{}: {id:?}: {why}", path.display());
    for m in &catalog.messages {
        let mut known = po::placeholders(&m.id);
        if let Some(p) = &m.id_plural {
            known.extend(po::placeholders(p));
            known.insert("n");
        }
        for form in &m.forms {
            if let Some(p) = po::placeholders(form).difference(&known).next() {
                fail(&m.id, format!("{{{p}}} is not a placeholder of the msgid"));
            }
        }
    }
}
