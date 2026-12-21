//! Build facts the firmware reports, parsed at compile time from the strings Cargo and build.rs
//! provide: the package version and the git commit.

/// A version component (`CARGO_PKG_VERSION_MAJOR` and friends) as a `u8`, as the PunderWorks app
/// descriptor and GetNodeInfo carry it. Fails the build if it isn't a decimal number up to 255.
pub const fn parse_u8(s: &str) -> u8 {
    let b = s.as_bytes();
    assert!(!b.is_empty(), "empty version component");
    let mut n: u32 = 0;
    let mut i = 0;
    while i < b.len() {
        assert!(b[i].is_ascii_digit(), "version component is not decimal");
        n = n * 10 + (b[i] - b'0') as u32;
        assert!(n <= 255, "version component over 255");
        i += 1;
    }
    n as u8
}

/// The short commit hash build.rs records (exactly 8 hex digits) as a `u32`, as GetNodeInfo's
/// `vcs_commit` carries it. Fails the build on anything else.
pub const fn parse_commit(s: &str) -> u32 {
    let b = s.as_bytes();
    assert!(b.len() == 8, "commit must be 8 hex digits");
    let mut n: u32 = 0;
    let mut i = 0;
    while i < b.len() {
        let d = match b[i] {
            c @ b'0'..=b'9' => c - b'0',
            c @ b'a'..=b'f' => c - b'a' + 10,
            c @ b'A'..=b'F' => c - b'A' + 10,
            _ => panic!("commit is not hex"),
        };
        n = (n << 4) | d as u32;
        i += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_components() {
        assert_eq!(parse_u8("0"), 0);
        assert_eq!(parse_u8("7"), 7);
        assert_eq!(parse_u8("255"), 255);
    }

    #[test]
    #[should_panic(expected = "over 255")]
    fn rejects_version_over_255() {
        parse_u8("256");
    }

    #[test]
    #[should_panic(expected = "not decimal")]
    fn rejects_non_decimal_version() {
        parse_u8("1a");
    }

    #[test]
    #[should_panic(expected = "empty")]
    fn rejects_empty_version() {
        parse_u8("");
    }

    #[test]
    fn parses_commits_in_either_case() {
        assert_eq!(parse_commit("00000000"), 0);
        assert_eq!(parse_commit("55ce79a0"), 0x55ce_79a0);
        assert_eq!(parse_commit("DEADBEEF"), 0xdead_beef);
    }

    #[test]
    #[should_panic(expected = "8 hex digits")]
    fn rejects_short_commit() {
        parse_commit("55ce79a");
    }

    #[test]
    #[should_panic(expected = "not hex")]
    fn rejects_non_hex_commit() {
        parse_commit("55ce79ag");
    }

    // Evaluated by the compiler: the firmware uses both in constants.
    const _: () = assert!(parse_u8("12") == 12 && parse_commit("0000000f") == 15);
}
