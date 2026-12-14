//! 本地代码片段识别：显著结构可直接命中，歧义较大的属性和配置需相互印证。
//! 不猜具体语言，不依赖来源应用；限制扫描范围，避免对完整大文件做解析。

const SAMPLE_BYTES: usize = 8 * 1024;

pub(super) fn looks_like_code(text: &str) -> bool {
    let mut sample = text[..text.floor_char_boundary(SAMPLE_BYTES)]
        .trim_start_matches('\u{feff}')
        .trim();
    // 保留原始文本，只从识别窗口中跳过行首注释，避免遮住多行结构。

    while sample.starts_with("//") || sample.starts_with("-- ") {
        let Some((_, rest)) = sample.split_once('\n') else {
            return false;
        };
        sample = rest.trim_start();
    }
    if structured(sample) || sql(sample) {
        return true;
    }

    // 单个 name: value、PORT=8080 或 [section] 也可能是消息、笔记或标签。
    let mut properties = 0;
    let mut settings = 0;
    let mut yaml_parent = false;
    let mut yaml_fields = 0;
    let mut section = false;
    for raw in sample.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with("//")
            || line.starts_with("/*")
            || line.starts_with("-- ")
        {
            continue;
        }
        if statement(line) || (line.len() != sample.len() && (markup(line) || style_rule(line))) {
            return true;
        }
        if let Some((key, value)) = line.split_once(':')
            && identifier(key)
        {
            let value = value.trim();
            if value.is_empty() {
                yaml_parent = true;
            } else if yaml_parent && raw.starts_with(char::is_whitespace) {
                yaml_fields += 1;
                if yaml_fields >= 2 || literal(value) {
                    return true;
                }
            } else if literal(value.trim_end_matches(','))
                && (value.ends_with(',') || properties > 0)
            {
                properties += 1;
            }
        }
        if let Some(key) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = key.split('.').all(identifier);
        }
        if let Some((key, value)) = line.split_once('=')
            && identifier(key.trim_end())
            && !value.trim().is_empty()
            && (section
                || key
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
        {
            settings += 1;
        }
        if properties >= 2 || settings >= 2 || (section && settings > 0) {
            return true;
        }
    }
    false
}

fn identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|ch| ch == '_' || ch.is_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_alphanumeric())
}

fn literal(value: &str) -> bool {
    value.starts_with(['"', '\'', '\x60'])
        || (value.len() <= 64 && value.parse::<f64>().is_ok())
        || matches!(value, "true" | "false" | "null")
}

fn structured(text: &str) -> bool {
    if markup(text) || style_rule(text) {
        return true;
    }
    if let Some(array) = text.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let array = array.trim();
        return (array.starts_with('{') && array.contains("\":"))
            || (array.contains(',') && array.split(',').all(|v| literal(v.trim())));
    }
    if let Some(body) = text.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        let body = body.trim();
        if let Some((key, val)) = body.split_once(':') {
            let key = key.trim_end();
            if key.starts_with('"') && key.ends_with('"') && !val.trim().is_empty() {
                return true;
            }
            // JS / React 对象字面量：两个属性，或单个带字面量值的属性。
            if identifier(key)
                && (literal(val.trim())
                    || val
                        .split_once(',')
                        .is_some_and(|(_, next)| next.contains(':')))
            {
                return true;
            }
        }
        return body.contains("=>") && (body.contains("</") || body.contains("/>"));
    }
    false
}

// 仅检查纯文本的标签结构，不检查剪贴板携带的 HTML/RTF 原始载荷。
fn markup(text: &str) -> bool {
    let text = text
        .strip_prefix("return ")
        .unwrap_or(text)
        .trim_end_matches(';');
    let Some(inner) = text.strip_prefix('<') else {
        return false;
    };
    if inner.starts_with("!DOCTYPE html")
        || inner.starts_with("?xml ")
        || (inner.starts_with('>') && inner.contains("</>"))
    {
        return true;
    }
    let name = inner
        .split([' ', '\t', '\n', '/', '>'])
        .next()
        .unwrap_or("");
    if !name.starts_with(|c: char| c.is_ascii_alphabetic())
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b':'))
    {
        return false;
    }
    inner.ends_with("/>")
        || inner
            .rsplit_once("</")
            .is_some_and(|(_, closing)| closing.strip_suffix('>') == Some(name))
}

fn style_rule(text: &str) -> bool {
    if let Some((attr, value)) = text.split_once('=') {
        let value = value.trim();
        if attr == "className"
            && matches!(
                (value.as_bytes().first(), value.as_bytes().last()),
                (Some(b'"'), Some(b'"')) | (Some(b'\''), Some(b'\'')) | (Some(b'{'), Some(b'}'))
            )
            || attr == "style" && value.starts_with("{{") && value.contains(':')
            || attr.starts_with("on")
                && attr.chars().nth(2).is_some_and(char::is_uppercase)
                && value.starts_with('{')
        {
            return true;
        }
    }
    if text.starts_with('@') {
        return (text.starts_with("@tailwind ")
            || text.starts_with("@apply ")
            || text.starts_with("@import "))
            && text.ends_with(';')
            || (text.starts_with("@supports ")
                || text.starts_with("@media ")
                || text.starts_with("@keyframes ")
                || text.starts_with("@layer "))
                && text.contains('{');
    }
    let (declaration, in_block) = if let Some((selector, body)) = text.split_once('{') {
        let selector = selector.trim();
        if selector.starts_with(['.', '#', '&', ':', '[', '*'])
            || selector
                .split(',')
                .all(|part| part.is_ascii() && identifier(part.trim()))
        {
            if body.trim_start().starts_with("@apply ") {
                return true;
            }
            (
                body.trim_start(),
                selector.starts_with(['.', '#', '&', ':', '[', '*']),
            )
        } else {
            return false;
        }
    } else {
        (text, false)
    };
    let Some((name, value)) = declaration.split_once(':') else {
        return false;
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'$'))
    {
        return false;
    }
    let name = name.split_once('-').map_or(name, |(root, _)| root);
    let css_property = in_block
        || name.is_empty()
        || name.starts_with('$')
        || matches!(
            name,
            "display"
                | "position"
                | "overflow"
                | "background"
                | "color"
                | "font"
                | "width"
                | "height"
                | "margin"
                | "padding"
                | "border"
                | "flex"
                | "gap"
                | "opacity"
                | "transform"
                | "transition"
                | "cursor"
                | "align"
                | "justify"
                | "text"
                | "line"
                | "grid"
                | "outline"
                | "filter"
        );
    css_property && !value.trim().is_empty() && value.ends_with([';', '}'])
}

// SQL 关键字必须与投影、表名、赋值或列定义成组出现，避免把 select 等日常动词当 SQL。
fn sql(text: &str) -> bool {
    let mut words = text.trim_end_matches(';').split_whitespace();
    let Some(verb) = words.next() else {
        return false;
    };
    let Some(first) = words.next() else {
        return false;
    };
    if verb.eq_ignore_ascii_case("select") {
        if text.ends_with(';') && literal(first) {
            return true;
        }
        // 缺少 SQL 标点或子句的全小写短句也可能是普通英文指令。
        let sql_syntax = verb == "SELECT" || text.contains([';', '*', ',', '(', '.', '_']);
        let mut prev = first;
        for next in words.by_ref() {
            if next.eq_ignore_ascii_case("from") {
                return words.next().is_some()
                    && words.next().map_or(sql_syntax, |clause| {
                        [
                            "where", "as", "join", "left", "right", "inner", "order", "group",
                            "limit", "offset", "union",
                        ]
                        .iter()
                        .any(|word| clause.eq_ignore_ascii_case(word))
                    });
            }
            if !prev.ends_with(',')
                && !prev.eq_ignore_ascii_case("distinct")
                && !prev.eq_ignore_ascii_case("as")
                && !next.eq_ignore_ascii_case("as")
            {
                return false;
            }
            prev = next;
        }
        return false;
    }
    if verb.eq_ignore_ascii_case("update") {
        return words
            .next()
            .is_some_and(|op| op.eq_ignore_ascii_case("set"))
            && text.contains('=');
    }
    if verb.eq_ignore_ascii_case("delete") {
        return first.eq_ignore_ascii_case("from")
            && words.next().is_some()
            && (text.ends_with(';')
                || words
                    .next()
                    .is_some_and(|s| s.eq_ignore_ascii_case("where")));
    }
    text.contains('(')
        && ((verb.eq_ignore_ascii_case("insert") && first.eq_ignore_ascii_case("into"))
            || (verb.eq_ignore_ascii_case("create") && first.eq_ignore_ascii_case("table")))
}

fn statement(mut line: &str) -> bool {
    if let Some((statement, _)) = line.split_once("//")
        && statement.trim_end().ends_with(';')
    {
        line = statement.trim_end();
    }
    if line.starts_with("#!/") || line.starts_with("#include <") || line.starts_with("#include \"")
    {
        return true;
    }
    if let Some(attribute) = line.strip_prefix("#[").and_then(|s| s.strip_suffix(']')) {
        return call_path(attribute).is_some()
            || (attribute.contains("::") && attribute.split("::").all(identifier));
    }
    if let Some((pattern, value)) = line.strip_suffix(',').and_then(|s| s.split_once("=>"))
        && (call_path(pattern.trim()).is_some() || call_path(value.trim()).is_some())
    {
        return true;
    }
    if let Some((key, value)) = line.strip_prefix("export ").and_then(|s| s.split_once('='))
        && identifier(key)
        && !value.is_empty()
    {
        return true;
    }
    if let Some((key, value)) = line.split_once(":=")
        && identifier(key.trim())
        && !value.trim().is_empty()
    {
        return true;
    }
    if let Some((key, value)) = line.split_once('=')
        && identifier(key.trim())
        && ((value.trim().starts_with('[') && value.contains(" for ") && value.contains(" in "))
            || call_path(value.trim()).is_some_and(|path| path.contains('.')))
    {
        return true;
    }

    if let Some(declaration) = line.strip_prefix("readonly ")
        && declaration.ends_with(';')
        && declaration
            .split_once(':')
            .is_some_and(|(k, _)| identifier(k))
    {
        return true;
    }
    if let Some(declaration) = line.strip_prefix("static ")
        && binding(declaration)
    {
        return true;
    }
    while let Some((modifier, rest)) = line.split_once(char::is_whitespace)
        && matches!(
            modifier,
            "pub"
                | "pub(crate)"
                | "pub(super)"
                | "async"
                | "unsafe"
                | "export"
                | "default"
                | "private"
                | "public"
                | "protected"
                | "final"
                | "static"
                | "abstract"
                | "override"
                | "readonly"
        )
    {
        line = rest.trim_start();
    }
    if expression(line) {
        return true;
    }

    let Some((keyword, rest)) = line.split_once(char::is_whitespace) else {
        return false;
    };
    let rest = rest.trim_start();
    match keyword {
        "fn" | "function" | "def" | "fun" | "func" => signature(rest),
        "use" => rest.contains("::") && rest.ends_with(';'),
        "import" => {
            rest.starts_with(['\'', '"'])
                || rest
                    .split_once(" from ")
                    .is_some_and(|(_, module)| module.starts_with(['\'', '"']))
                || rest.split_once(" as ").is_some_and(|(module, alias)| {
                    module.split('.').all(identifier) && identifier(alias)
                })
                || (rest.ends_with(';') && rest.contains('.'))
        }
        "from" => rest
            .split_once(" import ")
            .is_some_and(|(module, names)| module.split('.').all(identifier) && !names.is_empty()),
        "if" | "while" | "for" => condition(rest),
        "let" | "const" | "var" | "val" | "type" | "auto" => binding(rest),
        "struct" | "enum" | "trait" | "impl" | "match" | "mod" | "class" | "interface"
        | "namespace" => {
            rest.split_once('{')
                .is_some_and(|(head, _)| !head.trim().is_empty())
                || keyword == "class" && rest.ends_with(':')
        }
        "data" => rest.strip_prefix("class ").is_some_and(signature),
        // C 家族与 Java 的带类型声明；不把一般的「单词 + 括号」当作函数。
        ty if ty.starts_with(|c: char| c.is_ascii_uppercase())
            || matches!(
                ty,
                "int"
                    | "void"
                    | "float"
                    | "double"
                    | "bool"
                    | "boolean"
                    | "long"
                    | "string"
                    | "char"
                    | "short"
                    | "byte"
            ) =>
        {
            (rest.contains('{') && signature(rest))
                || (rest.ends_with(';') && rest.contains('=') && binding(rest))
        }
        _ => false,
    }
}

fn binding(rest: &str) -> bool {
    let Some((name, value)) = rest.split_once('=') else {
        return false;
    };
    let name = name.trim_end();
    if value.trim().is_empty() || value.starts_with('=') {
        return false;
    }
    if (name.starts_with('[') && name.ends_with(']'))
        || (name.starts_with('{') && name.ends_with('}'))
    {
        return true;
    }
    let name = name.strip_prefix("mut ").unwrap_or(name);
    identifier(
        name.split_once(':')
            .map_or(name, |(name, _)| name.trim_end()),
    )
}

fn signature(rest: &str) -> bool {
    rest.split_once('(')
        .is_some_and(|(name, _)| identifier(name.split_once('<').map_or(name, |(base, _)| base)))
}

fn condition(rest: &str) -> bool {
    if rest.starts_with('(') && rest.contains(") return ") && rest.ends_with(';') {
        return true;
    }
    if let Some((pattern, value)) = rest.strip_prefix("let ").and_then(|s| s.split_once('=')) {
        return call_path(pattern.trim()).is_some() && !value.trim().is_empty();
    }
    if rest.contains(" in ") && (rest.ends_with(':') || rest.contains("; do ")) {
        return true;
    }
    let Some(condition) = rest
        .split_once('{')
        .map(|(head, _)| head.trim())
        .or_else(|| rest.strip_suffix(':'))
    else {
        return false;
    };
    (condition.starts_with('(') && condition.ends_with(')'))
        || condition.contains("==")
        || condition.contains("!=")
        || identifier(condition)
        || call_path(condition).is_some()
}

fn call_path(expr: &str) -> Option<&str> {
    let expr = expr.strip_suffix('?').unwrap_or(expr);
    let expr = expr.strip_suffix(".await").unwrap_or(expr);
    let (path, _) = expr.strip_suffix(')')?.split_once('(')?;
    let path = path.strip_prefix('.').unwrap_or(path);
    let path = path.strip_suffix('!').unwrap_or(path);
    let path = path.split_once("::<").map_or(path, |(base, _)| base);
    path.split("::")
        .flat_map(|part| part.split('.'))
        .all(identifier)
        .then_some(path)
}

fn expression(line: &str) -> bool {
    if line.starts_with("std::") && line.contains("<<") && line.ends_with(';') {
        return true;
    }
    let value = line
        .strip_prefix("return ")
        .or_else(|| line.strip_prefix("await "))
        .unwrap_or(line);
    let expr = value.strip_suffix(';').unwrap_or(value).trim();
    if line.starts_with("return ")
        && (expr.contains("?.")
            || expr.contains("??")
            || (value.ends_with(';')
                && (matches!(expr, "true" | "false" | "null" | "None")
                    || expr.contains(['+', '*', '/', '-', '=']))))
    {
        return true;
    }
    if let Some((lhs, rhs)) = expr.split_once("=>") {
        let lhs = lhs.trim();
        if (identifier(lhs) && rhs.contains(['.', '(', '{', '[', '+', '-']))
            || (lhs.starts_with('(') && lhs.ends_with(')'))
            || lhs.split_once('(').is_some_and(|(path, args)| {
                path.split('.').all(identifier)
                    && (args.starts_with('(') || identifier(args.trim()))
            })
        {
            return true;
        }
    }
    let Some(path) = call_path(expr) else {
        return false;
    };
    if value.ends_with(';') {
        return line.starts_with("return ")
            || expr.contains(['.', ':', '_', '!', '"', ',', '?'])
            || expr.ends_with("()");
    }
    // JS 常省略分号。要求能辨认出回调、常用内建调用，或方法调用中有额外语法。
    value != line
        || path.starts_with("console.")
        || matches!(
            path,
            "print" | "println" | "fetch" | "setTimeout" | "setInterval"
        )
        || (path.contains('.')
            && (expr.contains("=>")
                || expr.contains(").")
                || expr.contains(['"', '\'', '{', '\x60'])))
}
