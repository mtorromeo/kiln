//! Which Savestates a core loads, by the core that wrote them.
//!
//! A core always loads the Savestates of a build with the same `.so`. Some
//! cores also load those of other builds, and [`RULES`] says which, from
//! tests that loaded a Savestate of each build of a core in every other
//! build of it: a load counted when the game went on from the saved scene.
//! A core with no rule, or a build whose version Kiln could not read, loads
//! only the Savestates of its own `.so`. Some builds accept a Savestate of
//! another build and then crash or stop the game, so a core gets a rule only
//! after such a test.

use std::cmp::Ordering;

use super::writers::CoreTag;

/// The other builds whose Savestates a core loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// Every build, of any version.
    AnyVersion,
    /// Every build of the same version.
    SameVersion,
    /// Every build of the same version or an older one.
    SameOrOlder,
}

/// The rule of each core, by its `library_name`.
///
/// - Beetle NeoPop, Beetle PCE Fast and Supafaust loaded the Savestates of
///   other versions both ways (v0.9.36 and v1.29, v0.9.38 and v1.31, 1.24
///   and 1.29), and so did blueMSX, whose builds give "svn" or "git" and a
///   commit as their version.
/// - Gambatte loads Savestates only between builds of the same variant:
///   "v0.5.0" and "v0.5.0-netlink" write Savestates of different sizes.
///   gpSP v0.91 and v1.1.0 reject each other's Savestates.
/// - FCEUmm, Nestopia, QuickNES, Beetle WonderSwan and Stella 2014 accepted
///   the Savestates of other builds of their version without a crash, on a
///   title screen that did not tell whether the game had loaded them.
/// - mGBA (0.8.3, 0.9.2, 0.10-dev) and Snes9x (1.61, 1.62.3) reject the
///   Savestates of newer versions.
/// - PCSX-ReARMed r22 and r23l accept a Savestate of r24l and crash or
///   stop, and Snes9x 2010 1.52.4 does the same with another build of
///   1.52.4, so neither has a rule.
const RULES: &[(&str, Rule)] = &[
    ("Beetle NeoPop", Rule::AnyVersion),
    ("Beetle PCE Fast", Rule::AnyVersion),
    ("Supafaust", Rule::AnyVersion),
    ("blueMSX", Rule::AnyVersion),
    ("Genesis Plus GX", Rule::SameVersion),
    ("PicoDrive", Rule::SameVersion),
    ("Gambatte", Rule::SameVersion),
    ("gpSP", Rule::SameVersion),
    ("Snes9x 2002", Rule::SameVersion),
    ("Snes9x 2005", Rule::SameVersion),
    ("Snes9x 2005 Plus", Rule::SameVersion),
    ("FCEUmm", Rule::SameVersion),
    ("Nestopia", Rule::SameVersion),
    ("QuickNES", Rule::SameVersion),
    ("Beetle WonderSwan", Rule::SameVersion),
    ("Stella 2014", Rule::SameVersion),
    ("mGBA", Rule::SameOrOlder),
    ("Snes9x", Rule::SameOrOlder),
];

/// Whether the core of `mine` loads a Savestate that the core of `theirs`
/// wrote.
pub fn loads(mine: &CoreTag, theirs: &CoreTag) -> bool {
    if mine.name != theirs.name {
        return false;
    }
    if mine.hash == theirs.hash {
        return true;
    }
    let Some(&(_, rule)) = RULES.iter().find(|(name, _)| *name == mine.name) else {
        return false;
    };
    let (Some(m), Some(t)) = (&mine.library_version, &theirs.library_version) else {
        return false;
    };
    let (m, t) = (release(m), release(t));
    match rule {
        Rule::AnyVersion => true,
        Rule::SameVersion => m == t,
        Rule::SameOrOlder => {
            m == t || matches!(compare(t, m), Some(Ordering::Less | Ordering::Equal))
        }
    }
}

/// The version without the commit that many builds add after it: a last
/// word of seven or more hex digits after a space or a dash. "1.99-688c90d5"
/// and "v1.7.4 5cdb318" are releases "1.99" and "v1.7.4".
fn release(version: &str) -> &str {
    let version = version.trim();
    match version.rfind([' ', '-']) {
        Some(i)
            if version.len() - i > 7 && version[i + 1..].bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            version[..i].trim_end()
        }
        _ => version,
    }
}

/// The order of two releases: their numbers part by part, and a release
/// with a suffix ("0.10-dev") before the same numbers without one. `None`
/// when one has no number or their suffixes differ.
fn compare(a: &str, b: &str) -> Option<Ordering> {
    let (an, asuf) = numbers(a)?;
    let (bn, bsuf) = numbers(b)?;
    let len = an.len().max(bn.len());
    let part = |n: &[u64], i: usize| n.get(i).copied().unwrap_or(0);
    let by_number = (0..len)
        .map(|i| part(&an, i).cmp(&part(&bn, i)))
        .find(|o| o.is_ne())
        .unwrap_or(Ordering::Equal);
    match (by_number, asuf, bsuf) {
        (Ordering::Equal, a, b) if a == b => Some(Ordering::Equal),
        (Ordering::Equal, "", _) => Some(Ordering::Greater),
        (Ordering::Equal, _, "") => Some(Ordering::Less),
        (Ordering::Equal, _, _) => None,
        (o, a, b) if a == b || a.is_empty() || b.is_empty() => Some(o),
        _ => None,
    }
}

/// The numbers of a release ("v1.62.3" gives 1, 62, 3) and what follows
/// them ("-dev").
fn numbers(release: &str) -> Option<(Vec<u64>, &str)> {
    let s = release.strip_prefix(['v', 'V']).unwrap_or(release);
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let parts: Vec<u64> = s[..end]
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    Some((parts, &s[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(name: &str, hash: &str, version: Option<&str>) -> CoreTag {
        CoreTag {
            name: name.into(),
            hash: hash.into(),
            version: None,
            library_version: version.map(str::to_owned),
        }
    }

    /// Whether a build of `name` with `mine` loads a Savestate of one with
    /// `theirs`, of another `.so`.
    fn loads_version(name: &str, mine: &str, theirs: &str) -> bool {
        loads(&tag(name, "a", Some(mine)), &tag(name, "b", Some(theirs)))
    }

    #[test]
    fn takes_the_commit_off_a_version() {
        assert_eq!(release("1.99-688c90d5"), "1.99");
        assert_eq!(release("1.99-0a4ec83"), "1.99");
        assert_eq!(release("v1.7.4 5cdb318"), "v1.7.4");
        assert_eq!(release("v0.5.0-netlink 7e02df6"), "v0.5.0-netlink");
        assert_eq!(release("0.10-dev ec5ecb26d"), "0.10-dev");
        assert_eq!(release("v1.1.0-74db5e5"), "v1.1.0");
        assert_eq!(release("(SVN) 3d3cc53"), "(SVN)");
        assert_eq!(release("1.62.3"), "1.62.3");
        assert_eq!(release("0.10-dev"), "0.10-dev");
    }

    #[test]
    fn orders_releases() {
        assert_eq!(compare("0.8.3", "0.9.2"), Some(Ordering::Less));
        assert_eq!(compare("0.9.2", "0.10-dev"), Some(Ordering::Less));
        assert_eq!(compare("0.10-dev", "0.10"), Some(Ordering::Less));
        assert_eq!(compare("1.61", "1.62.3"), Some(Ordering::Less));
        assert_eq!(compare("v1.62.3", "1.62.3"), Some(Ordering::Equal));
        assert_eq!(compare("1.0", "1"), Some(Ordering::Equal));
        assert_eq!(compare("r22", "r24l"), None);
        assert_eq!(compare("1.0-a", "1.0-b"), None);
    }

    #[test]
    fn the_same_build_always_loads() {
        let pcsx = tag("PCSX-ReARMed", "a", None);
        assert!(loads(&pcsx, &pcsx));
        assert!(!loads(&pcsx, &tag("PCSX-ReARMed", "b", Some("r22"))));
        assert!(!loads(&pcsx, &tag("Snes9x", "a", None)), "another core");
    }

    #[test]
    fn a_core_with_no_rule_loads_only_its_build() {
        assert!(!loads_version("PCSX-ReARMed", "r22 8fda5dd", "r24l"));
        assert!(!loads_version("Snes9x 2010", "1.52.4", "1.52.4 e86e546"));
    }

    #[test]
    fn an_unknown_version_counts_as_another_build() {
        let mine = tag("Genesis Plus GX", "a", Some("v1.7.4"));
        assert!(!loads(&mine, &tag("Genesis Plus GX", "b", None)));
        assert!(!loads(&tag("Genesis Plus GX", "b", None), &mine));
    }

    #[test]
    fn follows_the_tests_of_each_core() {
        assert!(loads_version("Genesis Plus GX", "v1.7.4 5cdb318", "v1.7.4"));
        assert!(loads_version("PicoDrive", "1.99-688c90d5", "1.99-0a4ec83"));
        assert!(loads_version(
            "Gambatte",
            "v0.5.0-netlink 7e02df6",
            "v0.5.0-netlink 45ee875"
        ));
        assert!(!loads_version(
            "Gambatte",
            "v0.5.0 981096d",
            "v0.5.0-netlink 45ee875"
        ));
        assert!(loads_version("gpSP", "v1.1.0-6250979", "v1.1.0-74db5e5"));
        assert!(!loads_version("gpSP", "v0.91 81649a2", "v1.1.0-74db5e5"));
        assert!(!loads_version("gpSP", "v1.1.0-74db5e5", "v0.91 81649a2"));
        assert!(loads_version("mGBA", "0.9.2 8198f8fd6", "0.8.3 6c8cafb"));
        assert!(loads_version(
            "mGBA",
            "0.10-dev 199a03e",
            "0.10-dev ec5ecb26d"
        ));
        assert!(!loads_version("mGBA", "0.8.3 6c8cafb", "0.9.2 8198f8fd6"));
        assert!(!loads_version(
            "mGBA",
            "0.9.2 8198f8fd6",
            "0.10-dev 199a03e"
        ));
        assert!(loads_version("Snes9x", "1.62.3", "1.61 bc3bbb2"));
        assert!(!loads_version("Snes9x", "1.61 bc3bbb2", "1.62.3"));
        assert!(loads_version(
            "Beetle NeoPop",
            "v0.9.36.1 f7c3931",
            "v1.29.0.0"
        ));
        assert!(loads_version(
            "Supafaust",
            "1.24.0 69553ca",
            "1.29.0 75c658c"
        ));
        assert!(loads_version("blueMSX", "git 29eca1e", "svn"));
        assert!(loads_version("FCEUmm", "(SVN) 3d3cc53", "(SVN) c291cee"));
        assert!(!loads_version("Nestopia", "1.51.1 1c38260", "1.52.0"));
    }

    #[test]
    fn every_core_has_one_rule() {
        let mut names: Vec<_> = RULES.iter().map(|(n, _)| *n).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), RULES.len());
    }
}
