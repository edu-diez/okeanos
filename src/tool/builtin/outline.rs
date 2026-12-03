use regex::Regex;
use std::path::Path;
use std::sync::OnceLock;

struct DeclarationPattern {
    regex: Regex,
    kind: &'static str,
    name_group: usize,
}

type PatternDefinition = (&'static str, &'static str, usize);
type PatternCache = OnceLock<Vec<DeclarationPattern>>;

#[derive(Clone, Copy)]
enum Language {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Go,
    Java,
    Kotlin,
    CSharp,
    C,
    Cpp,
    Markdown,
}

impl Language {
    fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "rs" => Some(Self::Rust),
            "py" | "pyi" => Some(Self::Python),
            "js" | "jsx" | "mjs" | "cjs" => Some(Self::JavaScript),
            "ts" | "tsx" | "mts" | "cts" => Some(Self::TypeScript),
            "go" => Some(Self::Go),
            "java" => Some(Self::Java),
            "kt" | "kts" => Some(Self::Kotlin),
            "cs" => Some(Self::CSharp),
            "c" => Some(Self::C),
            "cc" | "cpp" | "cxx" | "h" | "hh" | "hpp" | "hxx" => Some(Self::Cpp),
            "md" | "markdown" | "mdown" => Some(Self::Markdown),
            _ => None,
        }
    }

    fn patterns(self) -> &'static [DeclarationPattern] {
        static RUST: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();
        static PYTHON: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();
        static JAVASCRIPT: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();
        static TYPESCRIPT: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();
        static GO: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();
        static JAVA: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();
        static KOTLIN: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();
        static CSHARP: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();
        static C: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();
        static CPP: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();
        static MARKDOWN: OnceLock<Vec<DeclarationPattern>> = OnceLock::new();

        let (cache, definitions): (&PatternCache, &[PatternDefinition]) = match self {
            Self::Rust => (
                &RUST,
                &[
                    (
                        r#"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:async|unsafe|const|default|extern(?:\s+"[^"]+")?)\s+)*fn\s+([A-Za-z_]\w*)"#,
                        "function",
                        1,
                    ),
                    (
                        r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|trait|type|const|static|mod)\s+([A-Za-z_]\w*)",
                        "type",
                        1,
                    ),
                    (r"^\s*macro_rules!\s*([A-Za-z_]\w*)", "macro", 1),
                    (r"^\s*(?:unsafe\s+)?impl\b(.+?)\s*(?:\{|$)", "impl", 1),
                ],
            ),
            Self::Python => (
                &PYTHON,
                &[
                    (r"^\s*(?:async\s+)?def\s+([A-Za-z_]\w*)", "function", 1),
                    (r"^\s*class\s+([A-Za-z_]\w*)", "class", 1),
                ],
            ),
            Self::JavaScript => (
                &JAVASCRIPT,
                &[
                    (
                        r"^\s*(?:(?:export|default|declare|abstract|async|static|public|private|protected|readonly|override)\s+)*function\s*\*?\s*([A-Za-z_$][\w$]*)",
                        "function",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:export|default|declare|abstract)\s+)*class\s+([A-Za-z_$][\w$]*)",
                        "class",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:export|declare)\s+)*interface\s+([A-Za-z_$][\w$]*)",
                        "interface",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:export|declare)\s+)*type\s+([A-Za-z_$][\w$]*)",
                        "type",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:export|declare)\s+)*enum\s+([A-Za-z_$][\w$]*)",
                        "enum",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:export\s+)?(?:const|let|var)\s+)+([A-Za-z_$][\w$]*)\s*(?:<[^=]+>)?\s*=\s*(?:async\s*)?(?:function\b|<[^>]+>\s*)?(?:\([^)]*\)\s*=>|[A-Za-z_$][\w$]*\s*=>)",
                        "function",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:public|private|protected|static|async|override|abstract)\s+)*([A-Za-z_$][\w$]*)\s*(?:<[^;{}]+>)?\s*\([^;{}]*\)\s*(?::\s*[^={]+)?\s*\{",
                        "function",
                        1,
                    ),
                ],
            ),
            Self::TypeScript => (
                &TYPESCRIPT,
                &[
                    (
                        r"^\s*(?:(?:export|default|declare|abstract|async|static|public|private|protected|readonly|override)\s+)*function\s*\*?\s*([A-Za-z_$][\w$]*)",
                        "function",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:export|default|declare|abstract)\s+)*class\s+([A-Za-z_$][\w$]*)",
                        "class",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:export|declare)\s+)*interface\s+([A-Za-z_$][\w$]*)",
                        "interface",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:export|declare)\s+)*type\s+([A-Za-z_$][\w$]*)",
                        "type",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:export|declare)\s+)*enum\s+([A-Za-z_$][\w$]*)",
                        "enum",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:export\s+)?(?:const|let|var)\s+)+([A-Za-z_$][\w$]*)\s*(?:<[^=]+>)?\s*=\s*(?:async\s*)?(?:function\b|<[^>]+>\s*)?(?:\([^)]*\)\s*=>|[A-Za-z_$][\w$]*\s*=>)",
                        "function",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:public|private|protected|static|async|override|abstract)\s+)*([A-Za-z_$][\w$]*)\s*(?:<[^;{}]+>)?\s*\([^;{}]*\)\s*(?::\s*[^={]+)?\s*\{",
                        "function",
                        1,
                    ),
                ],
            ),
            Self::Go => (
                &GO,
                &[
                    (
                        r"^\s*func\s+(?:\([^)]*\)\s*)?([A-Za-z_]\w*)\s*(?:\[[^\]]+\])?\s*\(",
                        "function",
                        1,
                    ),
                    (
                        r"^\s*type\s+([A-Za-z_]\w*)\s+(?:struct|interface)\b",
                        "type",
                        1,
                    ),
                    (r"^\s*type\s+([A-Za-z_]\w*)\b", "type", 1),
                ],
            ),
            Self::Java => (
                &JAVA,
                &[
                    (
                        r"^\s*(?:(?:public|protected|private|abstract|final|static|sealed|non-sealed|partial)\s+)*(?:class|interface|enum|record)\s+([A-Za-z_$][\w$]*)",
                        "type",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:public|protected|private|static|final|abstract|synchronized|native|default|sealed|override|async)\s+)*(?:<[^>]+>\s*)?(?:[\w:.<>?,\[\]&*]+\s+)+([A-Za-z_$][\w$]*)\s*(?:<[^;{}]+>)?\s*\([^;{}]*\)\s*(?:throws\b[^{};]+)?\s*(?:\{|;|$)",
                        "function",
                        1,
                    ),
                ],
            ),
            Self::Kotlin => (
                &KOTLIN,
                &[
                    (
                        r"^\s*(?:(?:public|protected|private|internal|open|override|final|abstract|suspend|inline|tailrec|operator|infix|external|expect|actual)\s+)*fun\s+(?:<[^>]+>\s*)?([A-Za-z_]\w*)",
                        "function",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:public|protected|private|internal|open|abstract|data|sealed|enum|annotation|expect|actual)\s+)*(?:class|interface|object)\s+([A-Za-z_]\w*)",
                        "type",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:public|protected|private|internal)\s+)*typealias\s+([A-Za-z_]\w*)",
                        "type",
                        1,
                    ),
                ],
            ),
            Self::CSharp => (
                &CSHARP,
                &[
                    (
                        r"^\s*(?:(?:public|protected|private|internal|abstract|static|sealed|partial|readonly|ref)\s+)*(?:class|interface|enum|struct|record)\s+([A-Za-z_]\w*)",
                        "type",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:public|protected|private|internal|static|virtual|override|abstract|async|extern|partial|unsafe|new|sealed)\s+)*(?:<[^>]+>\s*)?(?:[\w:.<>?,\[\]&*]+\s+)+([A-Za-z_]\w*)\s*(?:<[^;{}]+>)?\s*\([^;{}]*\)\s*(?:\{|=>|;|$)",
                        "function",
                        1,
                    ),
                ],
            ),
            Self::C => (
                &C,
                &[
                    (
                        r"^\s*(?:(?:static|inline|extern|const|volatile|unsigned|signed|long|short)\s+)*(?:[\w:*]+\s+)+([A-Za-z_]\w*)\s*\([^;{}]*\)\s*(?:\{|;|$)",
                        "function",
                        1,
                    ),
                    (
                        r"^\s*(?:typedef\s+)?(?:struct|union|enum)\s+([A-Za-z_]\w*)",
                        "type",
                        1,
                    ),
                ],
            ),
            Self::Cpp => (
                &CPP,
                &[
                    (
                        r"^\s*(?:(?:class|struct|union|enum|namespace)\s+)(?:class\s+)?([A-Za-z_]\w*)",
                        "type",
                        1,
                    ),
                    (
                        r"^\s*(?:(?:static|inline|virtual|constexpr|friend|explicit|extern|unsigned|signed|long|short|const|volatile)\s+)*(?:[\w:<>?,*&]+\s+)+([A-Za-z_]\w*)\s*(?:<[^;{}]+>)?\s*\([^;{}]*\)\s*(?:const\b\s*)?(?:\{|;|$)",
                        "function",
                        1,
                    ),
                ],
            ),
            Self::Markdown => (
                &MARKDOWN,
                &[(r"^\s{0,3}(#{1,6})\s+(.+?)\s*#*\s*$", "heading", 2)],
            ),
        };
        cache.get_or_init(|| {
            definitions
                .iter()
                .map(|(regex, kind, name_group)| DeclarationPattern {
                    regex: Regex::new(regex).expect("outline patterns are valid"),
                    kind,
                    name_group: *name_group,
                })
                .collect()
        })
    }
}

/// Return an outline for a supported source or Markdown file.
///
/// The extraction is intentionally line-based; line numbers point to the
/// declaration's first line and nested declarations remain in source order.
pub(super) fn format_outline(path: &Path, content: &str) -> Option<String> {
    let language = Language::from_path(path)?;
    let patterns = language.patterns();
    let mut output = String::new();
    let mut count = 0usize;

    for (index, line) in content.lines().enumerate() {
        let declaration = patterns.iter().find_map(|pattern| {
            let captures = pattern.regex.captures(line)?;
            let name = captures.get(pattern.name_group)?.as_str().trim();
            if name.is_empty() {
                return None;
            }
            if pattern.kind == "function"
                && matches!(
                    name,
                    "if" | "for" | "while" | "switch" | "catch" | "return" | "new"
                )
            {
                return None;
            }
            let name = name.trim_end_matches('{').trim();
            Some((pattern.kind, name))
        });

        if let Some((kind, name)) = declaration {
            output.push_str(&format!("{:>6} {kind} {name}\n", index + 1));
            count += 1;
        }
    }

    if count == 0 {
        output.push_str("(no declarations or headings found)\n");
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outline(path: &str, content: &str) -> String {
        format_outline(Path::new(path), content).expect("supported file type")
    }

    #[test]
    fn outlines_rust_items_impls_and_nested_methods() {
        let result = outline(
            "lib.rs",
            "pub struct Store<T> {\n}\nimpl<T> Store<T> {\n    pub async fn get<U>(&self) {}\n}\n",
        );
        assert!(result.contains("1 type Store"));
        assert!(result.contains("3 impl <T> Store<T>"));
        assert!(result.contains("4 function get"));
    }

    #[test]
    fn outlines_python_decorated_nested_items_and_typescript_generics() {
        let python = outline(
            "module.py",
            "class Client:\n    @staticmethod\n    def connect[T](url):\n        def retry(): pass\n",
        );
        assert!(python.contains("1 class Client"));
        assert!(python.contains("3 function connect"));
        assert!(python.contains("4 function retry"));

        let typescript = outline(
            "module.ts",
            "export interface Box<T> {}\nexport const make = <T>(value: T) => value;\n",
        );
        assert!(typescript.contains("1 interface Box"));
        assert!(typescript.contains("2 function make"));

        let javascript = outline("module.js", "export function render() {}\n");
        assert!(javascript.contains("1 function render"));
    }

    #[test]
    fn outlines_go_java_kotlin_csharp_and_cpp_declarations() {
        assert!(
            outline(
                "store.go",
                "type Store[T any] struct {}\nfunc (s *Store[T]) Get[V any](v V) {}\n"
            )
            .contains("2 function Get")
        );
        assert!(
            outline(
                "Store.java",
                "class Store {\n    public <T> T get(T key) { return key; }\n}\n"
            )
            .contains("2 function get")
        );
        assert!(
            outline(
                "Store.kt",
                "class Store<T> {\n    suspend fun get(key: T): T = key\n}\n"
            )
            .contains("2 function get")
        );
        assert!(
            outline(
                "Store.cs",
                "class Store<T> {\n    public T Get<U>(U key) { return default; }\n}\n"
            )
            .contains("2 function Get")
        );
        assert!(
            outline(
                "store.hpp",
                "template <typename T>\nclass Store {\npublic:\n    T get(T key);\n};\n"
            )
            .contains("4 function get")
        );
        assert!(
            outline("store.c", "struct Store {\n    int get(int key);\n};\n")
                .contains("2 function get")
        );
    }

    #[test]
    fn outlines_markdown_headings_and_empty_supported_files() {
        let result = outline("guide.md", "# Guide\n\n  ## Details ##\n");
        assert!(result.contains("1 heading Guide"));
        assert!(result.contains("3 heading Details"));
        assert!(
            outline("empty.rs", "// nothing here\n")
                .contains("(no declarations or headings found)")
        );
    }
}
