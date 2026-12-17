use std::path::Path;

/// One gitignore-style rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternRule {
    pub negated: bool,
    pub dir_only: bool,
    pub anchored: bool,
    pub segments: Vec<String>,
}

/// Ordered set of rules; the last matching rule wins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PatternSet {
    rules: Vec<PatternRule>,
}

impl PatternSet {
    pub fn parse(lines: &[String]) -> Self {
        let mut rules = Vec::new();
        for line in lines {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut rule = PatternRule {
                negated: false,
                dir_only: false,
                anchored: false,
                segments: Vec::new(),
            };
            let mut rest = line;
            if let Some(r) = rest.strip_prefix('!') {
                rule.negated = true;
                rest = r;
            }
            if let Some(r) = rest.strip_prefix('/') {
                rule.anchored = true;
                rest = r;
            }
            if let Some(r) = rest.strip_suffix('/') {
                rule.dir_only = true;
                rest = r;
            }
            rule.segments = rest
                .split('/')
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect();
            if !rule.segments.is_empty() {
                rules.push(rule);
            }
        }
        Self { rules }
    }

    pub fn is_excluded(&self, relative: &Path, is_dir: bool) -> bool {
        let normalized = relative.to_string_lossy().replace('\\', "/");
        let path: Vec<&str> = normalized
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();

        let mut excluded = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            if rule_matches(rule, &path) {
                excluded = !rule.negated;
            }
        }
        excluded
    }
}

fn rule_matches(rule: &PatternRule, path: &[&str]) -> bool {
    if rule.anchored {
        return segments_match(&rule.segments, path);
    }
    // Unanchored rules match at any depth (an ancestor match counts too).
    (0..path.len()).any(|start| segments_match(&rule.segments, &path[start..]))
}

/// Matches `rule` against a prefix of `path`: once every rule segment is
/// consumed the rest of the path is covered by the matched ancestor.
fn segments_match(rule: &[String], path: &[&str]) -> bool {
    match rule.first() {
        None => true,
        Some(segment) if segment == "**" => {
            (0..=path.len()).any(|skip| segments_match(&rule[1..], &path[skip..]))
        }
        Some(segment) => match path.first() {
            Some(part) if wildcard_match(segment, part) => segments_match(&rule[1..], &path[1..]),
            _ => false,
        },
    }
}

/// `*` matches any run of characters, `?` exactly one, within one segment.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    #[cfg(windows)]
    let (pattern, text) = (pattern.to_lowercase(), text.to_lowercase());

    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<usize> = None;
    let mut resume = 0;

    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            resume = t;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            resume += 1;
            t = resume;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn rules(lines: &[&str]) -> PatternSet {
        PatternSet::parse(&lines.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn unanchored_rules_match_at_any_depth() {
        let set = rules(&["cache"]);
        assert!(set.is_excluded(Path::new("cache"), true));
        assert!(set.is_excluded(Path::new("a/b/cache"), true));
        assert!(!set.is_excluded(Path::new("a/cache_file.mp4"), false));
    }

    #[test]
    fn anchored_rules_match_only_from_the_root() {
        let set = rules(&["/build"]);
        assert!(set.is_excluded(Path::new("build"), true));
        assert!(!set.is_excluded(Path::new("a/build"), true));
    }

    #[test]
    fn double_star_spans_segments() {
        let set = rules(&["exports/**/*.mp4"]);
        assert!(set.is_excluded(Path::new("exports/a.mp4"), false));
        assert!(set.is_excluded(Path::new("exports/x/y/a.mp4"), false));
        assert!(!set.is_excluded(Path::new("other/a.mp4"), false));
    }

    #[test]
    fn directory_only_rules_ignore_files() {
        let set = rules(&["temp/"]);
        assert!(set.is_excluded(Path::new("temp"), true));
        assert!(!set.is_excluded(Path::new("temp"), false));
    }

    #[test]
    fn negations_win_when_last() {
        let set = rules(&["*.mp4", "!keep.mp4"]);
        assert!(set.is_excluded(Path::new("a.mp4"), false));
        assert!(!set.is_excluded(Path::new("keep.mp4"), false));
    }

    #[test]
    fn last_matching_rule_wins() {
        let set = rules(&["!a.mp4", "*.mp4"]);
        assert!(set.is_excluded(Path::new("a.mp4"), false));
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        assert!(rules(&["", "# note"]).is_excluded(Path::new("x"), false) == false);
    }

    #[test]
    fn question_mark_matches_one_character() {
        let set = rules(&["clip?.mp4"]);
        assert!(set.is_excluded(Path::new("clip1.mp4"), false));
        assert!(!set.is_excluded(Path::new("clip10.mp4"), false));
    }
}
