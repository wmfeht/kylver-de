// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn exclusions_match_folder_names_expanded_paths_and_normalize_rules() {
    let check = |ex: &SearchExclusions, path: &Path, dir: bool| {
        let base = path.file_name().expect("base");
        ex.is_excluded(path, base, dir)
    };

    let by_name = SearchExclusions::from_strings(&["cache".into()]);
    for (p, dir, expected) in [
        ("/project/cache", true, true),
        ("/other/CACHE", true, true),
        ("/project/cache/nested/file.py", false, true),
        ("/project/cache", false, false),
        ("/project/caches", true, false),
    ] {
        assert_eq!(check(&by_name, Path::new(p), dir), expected, "{p}");
    }

    let home = PathBuf::from("/home/test-user");
    let by_dir = SearchExclusions::from_strings_with_home(&["~/Secret/./nested//".into()], &home);
    for (suffix, expected) in [
        ("Secret/nested", true),
        ("Secret/nested/file.txt", true),
        ("Secret/nested-other/file.txt", false),
        ("Other/Secret/nested", false),
        ("secret/nested/file.txt", false),
    ] {
        assert_eq!(
            check(&by_dir, &home.join(suffix), true),
            expected,
            "{suffix}"
        );
    }

    let normalized = SearchExclusions::from_strings_with_home(
        &[
            " Cache/ ".into(),
            "cache".into(),
            "~/Secret//./nested".into(),
            home.join("Secret/nested").to_string_lossy().into_owned(),
            "relative/sub".into(),
            "~someone".into(),
            "/".into(),
            "~".into(),
            "/var/../".into(),
            ".".into(),
            "..".into(),
            "bad\0name".into(),
            home.to_string_lossy().into_owned(),
        ],
        &home,
    );
    assert_eq!(
        normalized,
        SearchExclusions::from_strings_with_home(
            &["cache".into(), "~/Secret/nested".into()],
            &home,
        )
    );
    assert!(!normalized.is_excluded(Path::new("/var/other"), std::ffi::OsStr::new("other"), true));
}
