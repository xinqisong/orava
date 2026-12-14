//! 用模拟的复制内容走真实捕获、去重和分类分页，不接触系统剪贴板。
use orava_core::{CaptureContext, CaptureOutcome, DeviceId, Format, Kind, RawClip, prepare};
use orava_store::{PageQuery, Store};
use tempfile::tempdir;

const CASES: &[(&str, Kind, &[&str])] = &[
    (
        "JavaScript",
        Kind::Code,
        &[
            "const answer = 42",
            "let visible = true",
            "import { readFile } from \"node:fs/promises\"",
            "export default function App() { return null }",
            "console.log(\"hello\")",
            "const next = items.map(x => x.id)",
            "rows.filter(row => row.ready).map(row => row.id)",
            "// 调试\r\n  document.querySelector(\"#app\").classList.add(\"visible\")",
            "const { id, name } = user",
            "button.addEventListener(\"click\", () => { setOpen(true) })",
            "const label = `hello ${name}`",
            "async function load() {\n  const data = await fetch(url)\n  return data.json()\n}",
            "export const view = () => ({ ready: true })",
            "if (ok) {\n  doWork()\n}",
            "await fetch(\"/health\")",
            "setCount(prev => prev + 1)",
            "document.getElementById(\"root\")",
            "const values = [1, 2, 3] // sample",
            "return user?.name ?? \"-\"",
            "if (!value) return null;",
            "return arr.map((row) => row.id)",
            "function sum(a, b) {\n  return a + b;\n}",
        ],
    ),
    (
        "TypeScript",
        Kind::Code,
        &[
            "type Props = { title: string; loading?: boolean }",
            "interface User {\n  id: number\n  name?: string\n}",
            "export type Status = \"ok\" | \"error\"",
            "const id: number = 1",
            "export async function get<T>(url: string): Promise<T> { return request(url) }",
            "import type { CSSProperties } from \"react\"",
            "const render = (item: Row): string => item.title",
            "const theme: Theme = { dark: true }",
            "type Mode = \"auto\" | \"light\"",
            "readonly id: string;",
        ],
    ),
    (
        "React",
        Kind::Code,
        &[
            "<div className=\"flex items-center\">Hi</div>",
            "<Button onClick={() => setOpen(true)} disabled={loading} />",
            "<>\r\n  <Header />\r\n  <main>{children}</main>\r\n</>",
            "return (\n  <section className={styles.panel}>{title}</section>\n)",
            "export const Card = ({ title }: Props) => <div>{title}</div>",
            "const [count, setCount] = useState(0)",
            "const [enabled, setEnabled] = useState<boolean>(false)",
            "useEffect(() => {\n  setLoading(true)\n}, [])",
            "className={cn(\"px-2\", active && \"text-red-500\")}",
            "className=\"flex gap-2 rounded-lg\"",
            "style={{ color: \"red\", padding: 8 }}",
            "const styles: React.CSSProperties = {\n  display: \"flex\",\n  alignItems: \"center\",\n}",
            "{ backgroundColor: \"#fff\", padding: 12 }",
            "display: \"flex\",\nflexDirection: \"column\",\ngap: 8,",
            "<Panel\n  title={title}\n  className=\"p-4\"\n/>",
            "{items.map((item) => <Row key={item.id} {...item} />)}",
            "export default () => <span>ok</span>",
            "<Card title=\"Song\" />",
            "return <Box shadow={true}>{title}</Box>;",
            "style={{backgroundColor: theme.bg, display: \"grid\"}}",
            "className={`card ${active ? \"on\" : \"\"}`}",
            "onClick={() => onSave(id)}",
            "fontSize: 14,\nlineHeight: 20",
            "useMemo(() => rows.slice(0, 2), [rows])",
            "<svg viewBox=\"0 0 10 10\"><circle cx=\"5\" /></svg>",
            "const Button: FC<Props> = ({name}) => (\n  <button>{name}</button>\n)",
            "<>Hi <Icon /></>",
        ],
    ),
    (
        "CSS/SCSS",
        Kind::Code,
        &[
            ".panel { display: flex; gap: 8px; }",
            "body { margin: 0 }",
            "#app > button:hover {\r\n  color: var(--accent);\r\n}",
            ":root { --panel-bg: #fff; }",
            ".card_title__A21 { font-weight: 600; }",
            "&:hover { background-color: #eee; }",
            "@media (width < 700px) {\n  .panel { width: 100%; }\n}",
            "display: flex;\njustify-content: space-between;",
            "background-color: #fff;",
            "@tailwind utilities;",
            "@apply flex items-center gap-2;",
            "@import \"tailwindcss\";",
            "$primary: #09f;\n.box { border: 1px solid $primary; }",
            "/* panel */\n.action { @apply bg-white px-2; }",
            ".wrapper:hover .name { white-space: nowrap; }",
            ".tile { filter: blur(1px); }",
            "html, body { margin: 0; }",
            ":global(.root) { inset: 0; }",
            ".card {\n  border-radius: var(--r);\n}",
            "--brand: oklch(0.75 0.19 45);",
            "@layer base { body { @apply text-gray-900; } }",
            "@supports (display: grid) { .cards { display: grid; } }",
        ],
    ),
    (
        "JSON",
        Kind::Code,
        &[
            "{\"status\":true,\"data\":[1,2]}",
            "{\n  \"name\": \"demo\",\n  \"options\": { \"enabled\": true }\n}",
            "[{\"id\":1},{\"id\":2}]",
            "[\"one\", \"two\", \"three\"]",
            "{\"data\":[{\"key\":1}]}",
            "[\"ok\", \"warn\"]",
            "[1, 2, 3]",
        ],
    ),
    (
        "HTML/XML",
        Kind::Code,
        &[
            "<p>Hello <b>world</b></p>",
            "<input type=\"text\" />",
            "<!DOCTYPE html>\n<html><body>ok</body></html>",
            "<?xml version=\"1.0\"?>\n<root><id>1</id></root>",
            "<widget key=\"x\">Text</widget>",
            "<?xml version=\"1.0\"?>",
        ],
    ),
    (
        "Python",
        Kind::Code,
        &[
            "def greet(name):\n    print(name)",
            "from pathlib import Path",
            "for item in items:\n    print(item)",
            "print(\"hello\")",
            "if __name__ == \"__main__\":\n    main()",
            "class Panel(QWidget):\n    pass",
            "items = [x * 2 for x in numbers]",
            "from os.path import join",
            "results = [row.id for row in rows if row.active]",
            "status = response.json()",
        ],
    ),
    (
        "Java/Kotlin",
        Kind::Code,
        &[
            "public class Main {\n    private int size;\n}",
            "public static void main(String[] args) { System.out.println(\"Hi\"); }",
            "private final List<String> names = new ArrayList<>();",
            "System.out.println(42);",
            "fun greet(name: String): String = \"Hello $name\"",
            "data class User(val id: Long, val name: String)",
            "val enabled = true",
            "List<String> labels = List.of(\"one\", \"two\");",
        ],
    ),
    (
        "Go",
        Kind::Code,
        &[
            "package main\n\nimport \"fmt\"\nfunc main() { fmt.Println(42) }",
            "func add(a, b int) int { return a + b }",
            "items := make([]string, 0)",
            "if err != nil {\n    return err\n}",
        ],
    ),
    (
        "C/C++/C#",
        Kind::Code,
        &[
            "#include <stdio.h>\nint main(void) { return 0; }",
            "int main() { return 0; }",
            "std::cout << \"hello\" << std::endl;",
            "auto value = std::make_unique<Foo>();",
            "using System;\nnamespace Demo { class Program {} }",
            "Console.WriteLine(\"ok\");",
            "public async Task<int> GetAsync() { return await Read(); }",
            "return a + b;",
            "for (int i = 0; i < 10; i++) { work(i); }",
        ],
    ),
    (
        "Rust",
        Kind::Code,
        &[
            "fn main() {}",
            "pub(crate) async fn read() -> Result<(), Error> { Ok(()) }",
            "let mut n: u32 = 1;",
            "self.queue.push_back(item);",
            "if let Some(id) = selected {\n  open(id);\n}",
            "ctx.store.insert(clip).await?;",
            "#[derive(Clone, Debug)]\nstruct Row { id: u32 }",
            "let ids = items\n  .iter()\n  .collect::<Vec<_>>();",
            "use std::collections::HashMap;",
            "println!(\"hi\");",
            "let keys = cache.keys().collect::<Vec<_>>();",
        ],
    ),
    (
        "SQL",
        Kind::Code,
        &[
            "SELECT id, name FROM users WHERE active = 1;",
            "select * from account",
            "SELECT\n  COUNT(*)\nFROM events\nWHERE ok = true",
            "INSERT INTO logs (level) VALUES (1);",
            "UPDATE items SET active = 0 WHERE id = 5;",
            "DELETE FROM logs WHERE created_at < NOW();",
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);",
            "SELECT 1;",
            "-- recent rows\nSELECT * FROM cards ORDER BY id DESC;",
            "select count(*) as total from clips;",
            "CREATE TABLE test(id INT);",
        ],
    ),
    (
        "Shell/Config",
        Kind::Code,
        &[
            "#!/usr/bin/env bash\nset -euo pipefail\necho \"$HOME\"",
            "export API_URL=\"https://example.org\"",
            "for f in *.txt; do echo \"$f\"; done",
            "HOST=localhost\nPORT=8080",
            "[server]\nport = 8080\nenabled = true",
            "server:\n  host: localhost\n  port: 8080",
            "#!/bin/sh\ncd /tmp",
            "export PATH=\"$HOME/bin:$PATH\"",
            "[package]\nname = \"demo\"",
        ],
    ),
    (
        "Notes",
        Kind::Text,
        &[
            "明天 15:30 开会；先看一下这件事。",
            "今天的计划：\n- [ ] 看代码\n- [ ] 买菜",
            "当前状态 (draft); 明天联系我！",
            "备注(重要);",
            "call support (urgent);",
            "notes(draft);",
            "meeting at 9:00; call foo.bar();",
            "fn key (keyboard shortcut)",
            "let me know when x = 2;",
            "use this link; it helps",
            "please use fn main() here",
            "这里需要 self.queue.push_back(item);",
            "普通备注：<div> 就是一个标签",
            "项目名字：Orava，颜色：#fff。",
            "John: Hello\nJane: Hi!",
            "Alice: hello\nBob: ok\nChris: yes",
            "2026-12-13 09:00 INFO crate::store: loaded {count: 3}",
            "09:00: Meeting\n12:00: Lunch",
            "{\"not a key\"}",
            "[todo] review tests",
            "这是一个 {占位符: 说明} 模板。",
            "Hello {name: value}",
            "status: active;",
            "name=\"alice\" data-mode=\"compact\"",
            "role=\"button\"",
            "color: red",
            "昨天 select a gift from this list",
            "select a gift from the list",
            "Select one from these options",
            "print this document",
            "import contacts from phone",
            "Version 1.2.3 (stable)",
            "@someone please check this",
            "echo hello",
            "npm install",
            "ls -la",
            "git status",
            "cd ~/work",
            "PORT=8080",
            "foo(bar)",
            "foo.bar(baz)",
            "{ hello }",
            "This is a list: item1; item2;",
            "D:\\code\\Kopio\\app\\src\\Panel.tsx",
            "/home/dev/code/project/src/main.rs",
            "example.com/path?q=a(b)",
            "# Tasks\n- [ ] Item (details)\n- [x] Other",
            "**Hello** [read](https://example.org)",
            "> 请增加 `const foo = 1` 作为示例。",
            "| title | status |\n| --- | --- |\n| card | ready |",
            "日程：\r\n09:30 会议\r\n17:30 下班",
            "普通文本里只包含 className=\"flex\" 字样",
            "if you have time {let me know}",
            "OK :)",
            "首行\n    缩进正文\n    另一行",
            "function key (F1)",
            "a = 1",
            "list: hello World",
            "2026-12-13: meeting;",
            "next-step: talk to Tom;",
            "select one from here",
            "please wait = now;",
            "请从这里选择 {A} 或 {B}。",
            "className=\"flex\" means a flexible layout",
            "Hello @Alice, see you in 10m!",
            "普通操作 => 完成",
            "Hello => world",
            "Check foo.bar(\"x\") before calling.",
            "[] todo: lunch",
            "[10:00, 12:30]",
            "status: active; due: tomorrow;",
            "color: red; 这是文档里的一个例子",
            "See this: <button>click</button>",
            "close(); then exit",
            "![](https://example.com/icon.png)",
            "1) Click \"Settings\"; 2) Save;",
            "foo=bar",
            "2026-12-13 10:16:00  INFO app.main() - ok",
            "origin/main: ready",
            "Please select x from y",
            "Use type Status = \"ok\" | \"bad\" here.",
            "<customer-name>",
            "echo \"hi\"",
            "pnpm dev",
            "export notes to file",
            "大家好，上面那个 print('hello') 是示例。",
            "Task:\n  Status: in progress",
        ],
    ),
    (
        "Links",
        Kind::Link,
        &[
            "https://example.org/api?fn=load()",
            "http://localhost:1420/app.tsx",
            "https://example.com/index.html#foo",
        ],
    ),
    (
        "Colors",
        Kind::Color,
        &["#ff6600", "rgb(20, 40, 60)", "oklch(0.71 0.12 35)"],
    ),
];

#[tokio::test]
async fn snippets_reach_the_correct_filter_after_capture_and_recopy() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut ctx = CaptureContext::new(DeviceId::from_bytes([7; 32]));
    let mut now = 1_000;
    let mut failures = Vec::new();
    for &(label, expected, cases) in CASES {
        let before = failures.len();
        for (i, &sample) in cases.iter().enumerate() {
            now += 1;
            let raw = RawClip {
                formats: vec![Format::text(sample)],
                source_app: None,
                is_sensitive: false,
                captured_at_ms: now,
            };

            // 每组首条模拟旧版本已按文本入库；重新复制要纠正分类且保留原 ID。
            if i == 0 && expected == Kind::Code {
                let CaptureOutcome::New(mut legacy) = prepare(raw.clone(), &mut ctx) else {
                    panic!("unexpected skip");
                };
                legacy.kind = Kind::Text;
                store.insert(legacy).await.unwrap();
            }
            let CaptureOutcome::New(clip) = prepare(raw, &mut ctx) else {
                panic!("unexpected skip");
            };
            let captured = clip.kind;
            let result = store.insert(clip).await.unwrap();
            assert_eq!(result.deduped, i == 0 && expected == Kind::Code);
            let id = result.summary.id;
            let page = |kind| {
                store.page(PageQuery {
                    kind: Some(kind),
                    limit: 1,
                    ..PageQuery::default()
                })
            };
            let code = page(Kind::Code).await.unwrap();
            let text = page(Kind::Text).await.unwrap();
            if captured != expected
                || result.summary.kind != expected
                || code.items.iter().any(|x| x.id == id) != (expected == Kind::Code)
                || text.items.iter().any(|x| x.id == id) != (expected == Kind::Text)
            {
                failures.push((label, i + 1));
            }
        }
        println!(
            "{label}: {}/{}",
            cases.len() - (failures.len() - before),
            cases.len()
        );
    }
    assert!(
        failures.is_empty(),
        "misclassified fixture indices: {failures:?}"
    );
}

#[tokio::test]
async fn mixed_editor_formats_use_only_plain_source_for_classification() {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut ctx = CaptureContext::new(DeviceId::from_bytes([8; 32]));
    let cases = [
        (
            Kind::Code,
            vec![
                Format::html("<pre>sample 1</pre>"),
                Format::text("const [open, setOpen] = useState(false)"),
            ],
        ),
        (
            Kind::Code,
            vec![
                Format::new("text/rtf", br"{\rtf1 sample 2}".to_vec()),
                Format::text("style={{ display: 'flex', gap: 4 }}"),
            ],
        ),
        (
            Kind::Code,
            vec![
                Format::html("<pre>sample 3</pre>"),
                Format::new(
                    "text/plain;charset=utf-8",
                    b".card {\r\n  padding: 8px;\r\n}".to_vec(),
                ),
            ],
        ),
        (
            Kind::RichText,
            vec![Format::html("<p class=\"foo\">Hello</p>")],
        ),
        (
            Kind::RichText,
            vec![
                Format::html("<pre>const x = 42</pre>"),
                Format::text("会议记录，明天见。"),
            ],
        ),
        (
            Kind::RichText,
            vec![Format::new("text/rtf", br"{\rtf1 Hello}".to_vec())],
        ),
    ];
    for (i, (expected, formats)) in cases.into_iter().enumerate() {
        let raw = RawClip {
            formats: formats.clone(),
            source_app: None,
            is_sensitive: false,
            captured_at_ms: 1_000 + i as u64,
        };
        let CaptureOutcome::New(clip) = prepare(raw, &mut ctx) else {
            panic!("unexpected skip");
        };
        let result = store.insert(clip).await.unwrap();
        assert_eq!(result.summary.kind, expected);
        let detail = store.get(result.summary.id).await.unwrap();
        assert_eq!(detail.formats.len(), formats.len());
        assert!(formats.iter().all(|f| detail.formats.contains(f)));
        for kind in [Kind::Code, Kind::Text, Kind::RichText] {
            let page = store
                .page(PageQuery {
                    kind: Some(kind),
                    limit: 10,
                    ..PageQuery::default()
                })
                .await
                .unwrap();
            assert_eq!(
                page.items.iter().any(|it| it.id == result.summary.id),
                kind == expected
            );
        }
    }
}
