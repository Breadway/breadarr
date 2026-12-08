//! Small path helpers shared by every breadarr frontend.

use std::path::Path;

/// Builds the per-item folder a series/movie lands in:
/// `{root}/{Title} ({Year})`, matching the convention the importer assumes
/// (`import_one` places a movie's file directly inside its
/// `media_item.root_folder`, and `season_dir` does the same for a show's
/// `Season NN` folders).
///
/// Characters that are illegal in a path segment on any supported platform
/// are replaced with `_`; `.`/`..` are replaced too, since they survive a
/// character-class filter and would otherwise let `root.join(...)` walk out
/// of the library root.
pub fn item_root_folder(root: &str, title: &str, year: Option<i64>) -> String {
    let sanitized: String = title
        .chars()
        .map(|c| if "/\\:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    let sanitized = if sanitized == "." || sanitized == ".." {
        "_".to_string()
    } else {
        sanitized
    };
    let folder_name = match year {
        Some(y) => format!("{sanitized} ({y})"),
        None => sanitized,
    };
    Path::new(root)
        .join(folder_name)
        .to_string_lossy()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::item_root_folder;

    #[test]
    fn replaces_dot_and_dotdot() {
        assert_eq!(item_root_folder("/lib", "..", None), "/lib/_");
        assert_eq!(item_root_folder("/lib", ".", None), "/lib/_");
        assert_eq!(item_root_folder("/lib", "..", Some(2020)), "/lib/_ (2020)");
    }

    #[test]
    fn sanitizes_hostile_characters() {
        assert_eq!(
            item_root_folder("/lib", "Foo: Bar/Baz", Some(2020)),
            "/lib/Foo_ Bar_Baz (2020)"
        );
    }

    #[test]
    fn omits_the_year_suffix_when_unknown() {
        assert_eq!(item_root_folder("/tv", "Some Show", None), "/tv/Some Show");
    }
}
