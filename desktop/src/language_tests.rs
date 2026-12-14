//! Захист від регресій мови: уся користувацька частина продукту — українською.
//!
//! Перевіряються *джерела* текстів, які бачить користувач, а не весь код:
//!
//! * `texts.rs` — рядки, які Rust передає у вікно вчителя;
//! * `ui/main.slint` — тексти вікна вчителя;
//! * `clients/web/index.html` і `app.js` — сторінка учня;
//! * відповідність кодів помилок протоколу текстам сторінки учня.
//!
//! Обмеження (навмисні, щоб не блокувати звичайний код):
//!
//! * ідентифікатори — односкладні рядки з малої літери (`"screen"`, `"rtc_offer"`,
//!   `"click"`) — вважаються технічними й не перевіряються. Тому англійське слово
//!   з малої літери без пробілів (`"retry"`) цим тестом не ловиться;
//! * логи й повідомлення розробникам не перевіряються;
//! * власні назви й технології з [`ALLOWED`] дозволені.

/// Латинські слова, дозволені в текстах: назви продукту, браузерів, ОС і технологій.
const ALLOWED: &[&str] = &[
    "Luna",
    "UDP",
    "TCP",
    "HTTP",
    "WebSocket",
    "WebRTC",
    "IPv",
    "QR",
    "Wi",
    "Fi",
    "Windows",
    "macOS",
    "Linux",
    "Android",
    "iOS",
    "ChromeOS",
    "Chrome",
    "Firefox",
    "Safari",
    "Edge",
    "Opera",
    "Samsung",
    "Internet",
    "NetworkManager",
    "dnsmasq",
    // Назва Wi-Fi мережі заняття (SSID «Luna-Classroom»).
    "Classroom",
];

/// Літери, яких немає в українській абетці.
const RUSSIAN_ONLY: &[char] = &['ы', 'э', 'ъ', 'ё', 'Ы', 'Э', 'Ъ', 'Ё'];

/// Чи схожий рядок на технічний ідентифікатор (а не на текст для людини).
fn is_identifier_like(s: &str) -> bool {
    !s.is_empty()
        && !s.contains(char::is_whitespace)
        && !s
            .chars()
            .any(|c| c.is_uppercase() || ('а'..='я').contains(&c))
}

/// Прибирає шаблонні підстановки `{…}` і `${…}`.
fn strip_placeholders(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in s.chars() {
        match c {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn has_cyrillic(s: &str) -> bool {
    s.chars().any(|c| {
        ('а'..='я').contains(&c.to_lowercase().next().unwrap_or(c))
            || "іїєґ".contains(c.to_lowercase().next().unwrap_or(c))
    })
}

/// «Connection lost.» / «Retry»: речення з великої літери без жодної кирилиці.
/// Для JS, де поруч із текстами є технічні рядки (`"use strict"`, `"NotAllowedError"`).
fn looks_like_english_text(s: &str) -> bool {
    let mut words = s.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    fn plain(w: &str) -> &str {
        w.trim_end_matches(['.', ',', ':', '!', '?', '…'])
    }
    let first = plain(first);
    let capitalized = first.len() >= 2
        && first.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && first.chars().skip(1).all(|c| c.is_ascii_lowercase());
    capitalized
        && words.all(|w| {
            plain(w)
                .chars()
                .all(|c| c.is_ascii_alphabetic() || c == '’' || c == '\'')
        })
}

/// Проблеми одного користувацького тексту (порожній список — усе гаразд).
/// `strict` — джерело містить лише тексти (Slint, HTML, `texts.rs`); інакше (JS)
/// без кирилиці перевіряються лише речення, схожі на англійські.
fn problems(text: &str, strict: bool) -> Vec<String> {
    let text = strip_placeholders(text);
    if !strict && !has_cyrillic(&text) {
        let mut found = Vec::new();
        if looks_like_english_text(&text) {
            found.push("схоже на англійський текст".to_owned());
        }
        return found;
    }
    let mut found = Vec::new();
    if let Some(c) = text.chars().find(|c| RUSSIAN_ONLY.contains(c)) {
        found.push(format!("російська літера «{c}»"));
    }
    if is_identifier_like(&text) {
        return found;
    }
    for word in text
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| w.chars().all(|c| c.is_ascii_alphabetic()) && w.len() >= 2)
    {
        if !ALLOWED.contains(&word) {
            found.push(format!("іншомовне слово «{word}»"));
        }
    }
    found
}

fn check_all(source: &str, strict: bool, texts: impl IntoIterator<Item = String>) {
    let bad: Vec<String> = texts
        .into_iter()
        .flat_map(|t| {
            problems(&t, strict)
                .into_iter()
                .map(move |p| format!("{p} у «{t}»"))
        })
        .collect();
    assert!(
        bad.is_empty(),
        "{source}: некоректна мова:\n  {}",
        bad.join("\n  ")
    );
}

/// Рядкові літерали `"…"` (і шаблонні `` `…` ``), без коментарів `//`.
fn string_literals(code: &str, backticks: bool) -> Vec<String> {
    let chars: Vec<char> = code.chars().collect();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < chars.len() {
        match chars[i] {
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
            }
            q @ ('"' | '`') if q == '"' || backticks => {
                let mut lit = String::new();
                i += 1;
                while i < chars.len() && chars[i] != q {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    if let Some(c) = chars.get(i) {
                        lit.push(*c);
                    }
                    i += 1;
                }
                out.push(lit);
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// Текстові вузли й користувацькі атрибути HTML (без `<script>`, `<style>` і коментарів).
fn html_texts(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        let text = rest[..start].trim();
        if !text.is_empty() {
            out.push(text.to_owned());
        }
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start + 1..start + end];
        for attr in ["aria-label", "placeholder", "title", "alt"] {
            if let Some(p) = tag.find(&format!("{attr}=\"")) {
                let value = &tag[p + attr.len() + 2..];
                if let Some(q) = value.find('"') {
                    out.push(value[..q].to_owned());
                }
            }
        }
        rest = &rest[start + end + 1..];
        let name = tag.split_whitespace().next().unwrap_or("");
        if name == "script" || name == "style" {
            let close = format!("</{name}>");
            rest = rest.find(&close).map_or("", |p| &rest[p..]);
        }
    }
    out
}

const SLINT: &str = include_str!("../ui/main.slint");
const INDEX_HTML: &str = include_str!("../../clients/web/index.html");
const APP_JS: &str = include_str!("../../clients/web/app.js");
const TEXTS_RS: &str = include_str!("texts.rs");
const PROTOCOL_RS: &str = include_str!("../../protocol/src/lib.rs");

#[test]
fn rust_texts_are_ukrainian() {
    // Лише код до тестів, без коментарів; формат-рядки перевіряються без підстановок.
    check_all(
        "desktop/src/texts.rs",
        true,
        string_literals(TEXTS_RS, false),
    );
}

#[test]
fn desktop_window_is_ukrainian() {
    let texts: Vec<String> = string_literals(SLINT, false)
        .into_iter()
        // Шляхи до іконок і підключення файлів — не тексти.
        .filter(|t| !t.ends_with(".svg") && !t.ends_with(".slint"))
        .collect();
    assert!(
        texts.len() > 60,
        "сканер не знайшов тексти вікна: {}",
        texts.len()
    );
    check_all("desktop/ui/main.slint", true, texts);
}

#[test]
fn student_page_is_ukrainian() {
    check_all("clients/web/index.html", true, html_texts(INDEX_HTML));
    check_all("clients/web/app.js", false, string_literals(APP_JS, true));
}

#[test]
fn every_protocol_error_code_has_ukrainian_text_on_student_page() {
    let body = PROTOCOL_RS
        .split("pub enum ErrorCode {")
        .nth(1)
        .and_then(|s| s.split("\n}").next())
        .expect("ErrorCode у protocol/src/lib.rs");
    let codes: Vec<String> = body
        .lines()
        .map(str::trim)
        .filter(|l| l.ends_with(',') && !l.starts_with("//") && !l.starts_with('#'))
        .map(|l| {
            let camel = l.trim_end_matches(',');
            let mut snake = String::new();
            for (i, c) in camel.chars().enumerate() {
                if c.is_uppercase() && i > 0 {
                    snake.push('_');
                }
                snake.extend(c.to_lowercase());
            }
            snake
        })
        .collect();
    assert!(
        codes.len() >= 10,
        "розбір ErrorCode не спрацював: {codes:?}"
    );
    let table = APP_JS
        .split("const ERROR_TEXT = {")
        .nth(1)
        .and_then(|s| s.split("};").next())
        .expect("ERROR_TEXT у app.js");
    for code in codes {
        let line = table
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("{code}:")))
            .unwrap_or_else(|| panic!("для коду `{code}` немає тексту в ERROR_TEXT"));
        assert!(
            line.chars()
                .any(|c| ('а'..='я').contains(&c.to_lowercase().next().unwrap())),
            "текст для `{code}` не українською: {line}"
        );
    }
}

#[test]
fn checker_catches_foreign_text_and_allows_proper_names() {
    let strict = |t: &str| problems(t, true);
    assert!(strict("Підключено").is_empty());
    assert!(strict("Спробуйте Chrome, Safari, Firefox або Edge.").is_empty());
    assert!(strict("Перевірте Wi-Fi і QR-код").is_empty());
    assert!(strict("Windows · macOS").is_empty());
    assert!(strict("{w}×{h} · {fps:.0} кадр/с").is_empty());
    assert!(strict("screen").is_empty(), "ідентифікатор не є текстом");
    assert!(strict("rtc_offer").is_empty());
    assert!(!strict("Connection lost").is_empty());
    assert!(!strict("Retry").is_empty());
    assert!(!strict("Помилка: connection failed").is_empty());
    assert!(!strict("Это русский текст").is_empty());
    assert!(!strict("Учитель завершыл").is_empty());
    // JS: технічні рядки проходять, англійські повідомлення — ні.
    let lenient = |t: &str| problems(t, false);
    assert!(lenient("use strict").is_empty());
    assert!(lenient("NotAllowedError").is_empty());
    assert!(lenient("M3 9v6h4l5 5V4L7 9H3z").is_empty());
    assert!(!lenient("Connection lost").is_empty());
    assert!(!lenient("Retry").is_empty());
    assert!(!lenient("Помилка: connection failed").is_empty());
}

#[test]
fn literal_scanner_ignores_comments_and_handles_escapes() {
    let lits = string_literals(
        "a: \"Привіт\"; // \"Hello\"\n/* \"Bye\" */ b: \"З \\\"лапками\\\"\";",
        false,
    );
    assert_eq!(lits, ["Привіт", "З \"лапками\""]);
}

// ---- коментарі й документація всього репозиторію ----

/// Типові російські слова, яких немає в українській мові. Разом із літерами
/// [`RUSSIAN_ONLY`] ловлять повернення російських коментарів і документів.
/// Англійські слова в коді тут навмисно не перевіряються.
const RUSSIAN_WORDS: &[&str] = &[
    "что",
    "это",
    "если",
    "только",
    "когда",
    "чтобы",
    "который",
    "которые",
    "нужно",
    "сейчас",
    "здесь",
    "также",
    "можно",
    "нельзя",
    "пока",
    "всегда",
    "сначала",
    "потому",
    "используется",
];

/// Теки й файли, що перевіряються (відносно кореня репозиторію).
const SCANNED: &[&str] = &[
    "README.md",
    "docs",
    "packaging",
    "scripts",
    "clients/web",
    "protocol/src",
    "core/src",
    "media/src",
    "media/tests",
    "media/examples",
    "network/src",
    "server/src",
    "server/tests",
    "desktop/src",
    "desktop/ui",
    "desktop/compat",
    "native-capture/README.md",
    "native-capture/docs",
    "native-capture/scripts",
    "native-capture/crates",
    "native-capture/Cargo.toml",
];

const SCANNED_EXT: &[&str] = &[
    "rs", "md", "py", "sh", "toml", "slint", "js", "mjs", "html", "css", "c", "in",
];

fn repo_files(path: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    if path.is_dir() {
        if path.file_name().is_some_and(|n| n == "target") {
            return;
        }
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for e in entries {
            repo_files(&e, out);
        }
    } else if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SCANNED_EXT.contains(&e))
    {
        out.push(path.to_owned());
    }
}

/// Прибирає `код` у зворотних лапках: там можуть бути назви й приклади, а не текст.
fn without_code_spans(line: &str) -> String {
    let mut out = String::new();
    for (i, part) in line.split('`').enumerate() {
        if i % 2 == 0 {
            out.push_str(part);
        }
    }
    out
}

fn russian_in(line: &str) -> Option<String> {
    let line = without_code_spans(line);
    if let Some(c) = line.chars().find(|c| RUSSIAN_ONLY.contains(c)) {
        return Some(format!("літера «{c}»"));
    }
    line.split(|c: char| !c.is_alphabetic())
        .map(str::to_lowercase)
        .find(|w| RUSSIAN_WORDS.contains(&w.as_str()))
        .map(|w| format!("слово «{w}»"))
}

#[test]
fn comments_and_docs_are_not_russian() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for p in SCANNED {
        repo_files(&root.join(p), &mut files);
    }
    assert!(
        files.len() > 50,
        "перевіряється замало файлів: {}",
        files.len()
    );
    let mut found = Vec::new();
    for file in &files {
        // Цей файл містить російські приклади для самоперевірки.
        if file.ends_with("desktop/src/language_tests.rs") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        for (n, line) in text.lines().enumerate() {
            if let Some(what) = russian_in(line) {
                let rel = file.strip_prefix(&root).unwrap_or(file);
                found.push(format!("{}:{}: {what}", rel.display(), n + 1));
            }
        }
    }
    assert!(
        found.is_empty(),
        "російський текст:\n  {}",
        found.join("\n  ")
    );
}

#[test]
fn russian_detector_examples() {
    assert!(russian_in("// Это русский комментарий").is_some());
    assert!(russian_in("/// Если поток закрыт").is_some());
    assert!(russian_in("// Ждём, пока портал ответит").is_some());
    assert!(russian_in("// Якщо потік закрито — чекаємо, поки портал відповість").is_none());
    assert!(russian_in("літери `ы э ъ ё` у прикладі коду").is_none());
    assert!(russian_in("fn read_only(&self) -> Result<()>").is_none());
}
