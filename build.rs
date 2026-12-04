use std::{collections::BTreeMap, env, fs, io, path::PathBuf};

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=Cargo.lock");
    let manifest = fs::read_to_string("Cargo.toml")?;
    let lock = fs::read_to_string("Cargo.lock")?;
    let mut versions = BTreeMap::new();
    let mut direct = BTreeMap::new();
    for package in lock.split("[[package]]").skip(1) {
        let mut lines = package.trim_start().lines();
        let Some(name) = lines.next().and_then(|line| value(line, "name")) else {
            continue;
        };
        if let Some(version) = lines.next().and_then(|line| value(line, "version")) {
            versions.insert(name, version);
        }
        if name == env!("CARGO_PKG_NAME") {
            for entry in lines.skip_while(|line| *line != "dependencies = [").skip(1) {
                let Some(reference) = entry
                    .trim()
                    .strip_prefix('"')
                    .and_then(|line| line.strip_suffix("\","))
                else {
                    break;
                };
                let mut parts = reference.split_whitespace();
                if let Some(name) = parts.next() {
                    direct.insert(name, parts.next());
                }
            }
        }
    }

    let mut dependencies = String::new();
    for name in manifest
        .lines()
        .skip_while(|line| *line != "[dependencies]")
        .skip(1)
        .map(str::trim)
        .take_while(|line| !line.starts_with('['))
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('=').map(|(name, _)| name.trim()))
    {
        let resolved = direct
            .get(name)
            .and_then(|version| version.or_else(|| versions.get(name).copied()))
            .ok_or_else(|| io::Error::other(format!("Missing locked dependency {name}")))?;
        dependencies.push_str(&format!("{name}\t{resolved}\n"));
    }
    let out =
        PathBuf::from(env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("Missing OUT_DIR"))?);
    fs::write(out.join("about-dependencies.txt"), dependencies)
}

fn value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.strip_prefix(key)?
        .strip_prefix(" = \"")?
        .strip_suffix('"')
}
