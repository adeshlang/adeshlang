//! Names are followed to what they refer to. In each source `«»` surrounds the
//! places that belong together; the request is made on the first one.

// `Url` has a cache inside, which its hash ignores.
#![allow(clippy::mutable_key_type)]

use als::references::References;
use als::uri_compat::Url;
use als::workspace::WorkspaceIndex;
use lsp_types::Position;
use std::collections::BTreeSet;
use std::str::FromStr;

type Place = (String, u32, u32);

fn uri(file: &str) -> Url {
    Url::from_str(&format!("file:///C:/app/{file}")).unwrap()
}

struct Case {
    workspace: WorkspaceIndex,
    files: Vec<(String, String)>,
    marked: BTreeSet<Place>,
    first: Place,
}

fn case(files: &[(&str, &str)]) -> Case {
    let mut workspace = WorkspaceIndex::new();
    let mut plain = Vec::new();
    let mut marked = Vec::new();
    for (file, source) in files {
        let text = source.replace(['«', '»'], "");
        for (line, content) in source.lines().enumerate() {
            let mut col = 0;
            for c in content.chars() {
                match c {
                    '«' => marked.push((file.to_string(), line as u32, col)),
                    '»' => {}
                    c => col += c.len_utf16() as u32,
                }
            }
        }
        workspace.open_document(&uri(file), &text);
        assert!(
            workspace.get_index(&uri(file)).unwrap().errors.is_empty(),
            "{file} does not parse: {:?}",
            workspace.get_index(&uri(file)).unwrap().errors
        );
        plain.push((file.to_string(), text));
    }
    Case {
        workspace,
        files: plain,
        first: marked[0].clone(),
        marked: marked.into_iter().collect(),
    }
}

impl Case {
    /// Every marked place leads to all of the others and to nothing else.
    fn holds(&self) {
        for place in &self.marked {
            let found = References::find(
                &self.workspace,
                &uri(&place.0),
                Position::new(place.1, place.2),
            )
            .unwrap_or_else(|| panic!("nothing at {place:?}"));
            let places: BTreeSet<Place> = found
                .certain
                .iter()
                .map(|l| {
                    let file = l.uri.to_string();
                    let file = file.rsplit('/').next().unwrap().to_string();
                    (file, l.range.start.line, l.range.start.character)
                })
                .collect();
            assert_eq!(places, self.marked, "from {place:?}");
            assert!(found.possible.is_empty(), "{:?}", found.possible);
        }
    }

    fn rename(&self, to: &str) -> Result<Vec<String>, String> {
        let at = Position::new(self.first.1, self.first.2);
        let edit = References::rename(&self.workspace, &uri(&self.first.0), at, to)?;
        let changes = edit.changes.unwrap();
        Ok(self
            .files
            .iter()
            .map(|(file, text)| {
                let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
                let mut edits = changes.get(&uri(file)).cloned().unwrap_or_default();
                edits.sort_by_key(|e| std::cmp::Reverse(e.range.start));
                for edit in edits {
                    let line = &mut lines[edit.range.start.line as usize];
                    let units: Vec<u16> = line.encode_utf16().collect();
                    let (from, to) = (
                        edit.range.start.character as usize,
                        edit.range.end.character as usize,
                    );
                    *line = String::from_utf16(&units[..from]).unwrap()
                        + &edit.new_text
                        + &String::from_utf16(&units[to..]).unwrap();
                }
                lines.join("\n")
            })
            .collect())
    }
}

#[test]
fn files_that_do_not_import_each_other_are_separate() {
    let two = case(&[
        ("broken.adesh", "let «total» = 1;\nprint(«total»);\n"),
        (
            "main.adesh",
            "fn total(): int { return 2; }\nprint(total());\n",
        ),
    ]);
    two.holds();
    let after = two.rename("sum").unwrap();
    assert_eq!(after[0], "let sum = 1;\nprint(sum);");
    assert_eq!(after[1], two.files[1].1.trim_end());
}

#[test]
fn imports_lead_to_the_declaration() {
    case(&[
        ("lib.adesh", "export fn «total»(a: int): int { return a; }\nexport fn twice(a: int): int { return «total»(a) * 2; }\n"),
        ("named.adesh", "import { «total», twice } from \"./lib\";\nprint(«total»(1));\nfn f(total: int): int { return total; }\n"),
        ("whole.adesh", "import \"./lib\";\nprint(lib.«total»(1));\n"),
        ("alias.adesh", "import \"./lib\" as q;\nprint(q.«total»(1));\nlet total = 3;\nprint(total);\n"),
        ("other.adesh", "fn total(): int { return 2; }\n"),
    ])
    .holds();
}

#[test]
fn each_block_has_its_own_names() {
    case(&[(
        "a.adesh",
        "let n = 1;\n{\n    let «n» = 2;\n    print(«n»);\n}\nprint(n);\n",
    )])
    .holds();
    case(&[(
        "a.adesh",
        "let «n» = 1;\n{\n    let n = 2;\n    print(n);\n}\nfn f(): int { return «n»; }\nprint(f());\n",
    )])
    .holds();
    case(&[(
        "a.adesh",
        "for (let «i» = 0; «i» < 3; «i»++) {\n    print(«i»);\n}\nfor (i of [1, 2]) { print(i); }\nlet i = 4;\n",
    )])
    .holds();
    case(&[(
        "a.adesh",
        "let e = 1;\ntry { print(e); } catch («e») { print(«e»); }\nprint(e);\n",
    )])
    .holds();
}

#[test]
fn parameters_belong_to_their_function() {
    case(&[(
        "a.adesh",
        "struct Item { price: int }\nfn f(«price»: int, m: Map<string, Item>): int { return «price» * 2; }\nfn g(price: int): int { return price; }\nlet item = Item { price: 3 };\nprint(item.price);\n",
    )])
    .holds();
    case(&[(
        "a.adesh",
        "let a = 1;\nlet f = («a», b) => «a» * b;\nlet g = a => a + 1;\nprint(f(a, 2));\nprint(g(a));\n",
    )])
    .holds();
    case(&[(
        "a.adesh",
        "class A {\n    x: int;\n    constructor(«x»: int) { this.x = «x»; }\n    add(x: int): int { return this.x + x; }\n}\n",
    )])
    .holds();
}

#[test]
fn names_inside_templates_count() {
    let text = case(&[(
        "a.adesh",
        "let «user» = \"é\";\nlet user2 = 1;\nprint(`é ${«user»} user ${user2 + «user».length}\n  ${«user»}`);\nprint(«user»);\n",
    )]);
    text.holds();
    assert!(text.rename("name").unwrap()[0].contains("${name} user ${user2 + name.length}"));
}

#[test]
fn members_follow_the_type() {
    case(&[(
        "a.adesh",
        "class Dog {\n    «name»: string;\n    constructor(name: string) { this.«name» = name; }\n    bark(): string { return this.«name»; }\n}\nclass Cat {\n    name: string;\n    constructor(name: string) { this.name = name; }\n}\nlet d = new Dog(\"a\");\nlet c = new Cat(\"b\");\nprint(d.«name»);\nprint(c.name);\n",
    )])
    .holds();
    case(&[(
        "a.adesh",
        "struct P { «x»: int }\nlet p = P { «x»: 1 };\nlet x = 5;\nprint(p.«x» + x);\n",
    )])
    .holds();
    case(&[(
        "a.adesh",
        "enum Color { «Red», Blue(int) }\nlet c = Color.«Red»;\nlet t = match (c) { «Red» => 1, _ => 2 };\n",
    )])
    .holds();
}

#[test]
fn overrides_change_together() {
    case(&[(
        "a.adesh",
        "class Base {\n    «run»(): int { return 1; }\n}\nclass Left extends Base {\n    «run»(): int { return super.«run»() + 1; }\n}\nclass Other {\n    run(): int { return 3; }\n}\nlet a = new Left();\nprint(a.«run»());\nlet b = new Other();\nprint(b.run());\n",
    )])
    .holds();
}

#[test]
fn types_are_followed_through_annotations_and_files() {
    case(&[
        ("models.adesh", "export class «User» {\n    name: string;\n    constructor(name: string) { this.name = name; }\n}\nfn all(): Array<«User»> { return []; }\n"),
        ("main.adesh", "import { «User» } from \"./models\";\nlet u: «User» = new «User»(\"a\");\nclass Admin extends «User» { }\n"),
    ])
    .holds();
}

#[test]
fn a_rename_that_would_change_the_program_is_refused() {
    let refused = |source: &str, to: &str| {
        case(&[("a.adesh", source)])
            .rename(to)
            .expect_err("is renamed")
    };
    let clash = refused("let «a» = 1;\nlet b = 2;\nprint(a + b);\n", "b");
    assert_eq!(clash, "`b` is already used in a.adesh on line 2");
    // `b` inside the function would mean the parameter.
    refused("let b = 2;\nfn f(«a»: int): int { return a + b; }\n", "b");
    refused("let «a» = 1;\nfn f(b: int): int { return a + b; }\n", "b");
    refused("class C {\n    «a»: int;\n    b: int;\n}\n", "b");
    refused(
        "extern \"m\" { fn «sqrt»(x: f64) -> f64; }\nprint(sqrt(4.0));\n",
        "root",
    );
    assert_eq!(refused("«print»(1);\n", "show"), "`print` is part of Adesh");
    refused("let s = \"a\";\ns.«length»;\n", "size");
    refused("let «a» = 1;\n", "let");
    let unsure = refused(
        "class A {\n    «id»: int;\n}\nclass B {\n    id: int;\n}\nfn f(v) { return v.id; }\n",
        "key",
    );
    assert!(unsure.contains("line 7"), "{unsure}");
    // No clash: the other name is in a block of its own.
    case(&[(
        "a.adesh",
        "let «a» = 1;\n{ let b = 2; print(b); }\nprint(a);\n",
    )])
    .rename("b")
    .unwrap();
}
