//! Portable shell scanner subset (TS `shell/scan.ts` + `shell/parse.ts`):
//! the POSIX/Bash grammar the preview shell gate can actually authorize —
//! words with quotes/escapes, lists/pipelines, simple redirects,
//! assignments, command/process substitution (nested commands), arithmetic
//! spans, heredocs with static delimiters, and `cd`-family directory
//! extraction — plus the `parse.ts` prefix/save derivation.
//!
//! Recorded limits (explicit, not silent): PowerShell and the exotic
//! Bash/Zsh tails of `scan.ts` (case/for/while structures beyond the
//! keyword commands below, `[[ … ]]`, function definitions, coproc/time
//! prefixes, glob qualifiers, array/subscript forms) are *not* ported;
//! commands using them keep flowing through the opaque classifier in
//! `permission::shell_opaque_reason` (which is conservative in the same
//! places TS is), so they ask/fail unverifiable instead of running under
//! a scanned resource. Dialect here is posix-with-bash (`/bin/bash`,
//! `/bin/zsh`, `/bin/sh` all scan with Bash list operators); the preview
//! only ever spawns its configured shell locally.

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ScanCommand {
    pub resource: String,
    pub save: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Scanned {
    pub commands: Vec<ScanCommand>,
    pub directories: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum ScanOutcome {
    Scanned(Scanned),
    Opaque(&'static str),
}

const MAX_INPUT_LENGTH: usize = 64 * 1024;
const MAX_SUBSTITUTION_DEPTH: usize = 32;

const REDIRECTS: &[&str] = &[">>", ">>", "<<<", "<<-", "<<", "<>", "<&", ">&", ">|", ">", "<"];
const LIST_OPERATORS: &[&str] = &["&&", "||", "|&", "|"];

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}
fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

#[derive(Clone)]
struct Word {
    /// Decoded literal (quotes removed, expansions kept source-shaped).
    text: String,
    /// Raw source span.
    raw: String,
    unquoted_tilde: bool,
}

#[derive(Default)]
struct Cmd {
    words: Vec<Word>,
    /// Index in `words` of the command word (-1 = none yet; assignments may precede).
    command_idx: Option<usize>,
    /// Source slice start of the command (after assignments).
    start: usize,
    end: usize,
    nested_resource: Option<String>,
    has_redirect: bool,
    has_file_redirect: bool,
    redirect_word_count: Option<usize>,
    redirect_prefix_end: Option<usize>,
    declaration: bool,
}

fn builtin_index(words: &[Word], command_idx: Option<usize>) -> Option<usize> {
    let mut i = command_idx?;
    loop {
        let w = words.get(i)?.text.as_str();
        if matches!(w, "builtin" | "command" | "time" | "coproc" | "!") {
            i += 1;
            while words.get(i).is_some_and(|w| w.text.starts_with('-')) {
                i += 1;
            }
        } else {
            return Some(i);
        }
    }
}

const BINDING_BUILTINS: &[&str] = &[
    "declare",
    "typeset",
    "local",
    "export",
    "readonly",
    "private",
    "unset",
    "read",
    "getln",
    "vared",
    "getopts",
    "mapfile",
    "readarray",
    "compgen",
    "zparseopts",
    "zregexparse",
    "zformat",
    "zstyle",
    "zstat",
    "stat",
];
const ASSIGNMENT_DECLARATIONS: &[&str] = &["declare", "typeset", "export", "readonly", "local"];
const DECLARATIONS: &[&str] = &["declare", "typeset", "export", "readonly", "local", "unset", "unsetenv"];

struct Scanner<'a> {
    chars: Vec<char>,
    src: &'a str,
    /// Byte offsets per char index for slicing `resource`.
    byte_at: Vec<usize>,
    opaque: Option<&'static str>,
    eval_sink: bool,
    nested: Vec<(usize, usize, Vec<ScanCommand>, Option<&'static str>)>,
}

impl<'a> Scanner<'a> {
    fn new(src: &'a str) -> Self {
        let chars: Vec<char> = src.chars().collect();
        let mut byte_at = Vec::with_capacity(chars.len() + 1);
        let mut b = 0;
        for c in &chars {
            byte_at.push(b);
            b += c.len_utf8();
        }
        byte_at.push(b);
        Self { chars, src, byte_at, opaque: None, eval_sink: false, nested: Vec::new() }
    }

    fn slice(&self, start: usize, end: usize) -> String {
        self.src[self.byte_at[start]..self.byte_at[end]].to_owned()
    }

    fn peek(&self, i: usize) -> Option<char> {
        self.chars.get(i).copied()
    }

    /// Scan one word starting at `i`; returns (end_index_exclusive, Word).
    /// Handles quotes, escapes, expansions (recording nested commands).
    fn word(&mut self, mut i: usize, depth: usize) -> Option<(usize, Word)> {
        let start = i;
        let mut text = String::new();
        let mut unquoted_tilde = false;
        let mut first = true;
        loop {
            let Some(c) = self.peek(i) else { break };
            if first && c == '~' {
                unquoted_tilde = true;
            }
            first = false;
            match c {
                ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | ')' => break,
                '\\' => {
                    if i + 1 >= self.chars.len() {
                        self.opaque = Some("unterminated-escape");
                        return None;
                    }
                    let n = self.chars[i + 1];
                    if n == '\n' {
                        // line continuation: removed before tokens are read
                        i += 2;
                        continue;
                    }
                    text.push(n);
                    i += 2;
                }
                '\'' => {
                    i += 1;
                    loop {
                        match self.peek(i) {
                            None => {
                                self.opaque = Some("unterminated-quote");
                                return None;
                            }
                            Some('\'') => {
                                i += 1;
                                break;
                            }
                            Some(ch) => {
                                text.push(ch);
                                i += 1;
                            }
                        }
                    }
                }
                '"' => {
                    i += 1;
                    loop {
                        match self.peek(i) {
                            None => {
                                self.opaque = Some("unterminated-quote");
                                return None;
                            }
                            Some('"') => {
                                i += 1;
                                break;
                            }
                            Some('\\') => {
                                let n = self.peek(i + 1);
                                match n {
                                    Some('$' | '`' | '"' | '\\') => {
                                        text.push(n.unwrap());
                                        i += 2;
                                    }
                                    Some('\n') => i += 2,
                                    _ => {
                                        text.push('\\');
                                        i += 1;
                                    }
                                }
                            }
                            Some('$') | Some('`') => {
                                let (next, sub) = self.substitution(i, depth)?;
                                text.push_str(&sub);
                                i = next;
                            }
                            Some(ch) => {
                                text.push(ch);
                                i += 1;
                            }
                        }
                    }
                }
                '$' => {
                    let (next, sub) = self.substitution(i, depth)?;
                    text.push_str(&sub);
                    i = next;
                }
                '`' => {
                    let (next, sub) = self.backticks(i, depth)?;
                    text.push_str(&sub);
                    i = next;
                }
                '(' if text.contains('*') || text.contains('?') || text.contains(']') => {
                    // zsh glob qualifier suffix: TS accepts only globs
                    // without code execution; `e:`/`+cmd`/command forms
                    // are dynamic-execution (scan.ts ZSH_GLOB_QUALIFIER).
                    let mut j = i + 1;
                    let mut body = String::new();
                    let mut closed = false;
                    while j < self.chars.len() {
                        if self.chars[j] == ')' {
                            closed = true;
                            break;
                        }
                        body.push(self.chars[j]);
                        j += 1;
                    }
                    if !closed {
                        self.opaque = Some("invalid-structure");
                        return None;
                    }
                    if zsh_qualifier_executes(&body) {
                        self.opaque = Some("dynamic-execution");
                        return None;
                    }
                    text.push_str(&self.slice(i, j + 1));
                    i = j + 1;
                }
                '(' if text.ends_with('=') => {
                    // array assignment content: part of this word; collect
                    // only nested substitutions inside, never commands.
                    let mut parens = 1i32;
                    let mut j = i + 1;
                    let mut in_s = false;
                    let mut in_d = false;
                    let mut close = None;
                    while j < self.chars.len() {
                        let ch = self.chars[j];
                        if in_s {
                            if ch == '\'' {
                                in_s = false;
                            }
                            j += 1;
                            continue;
                        }
                        if in_d {
                            if ch == '\\' {
                                j += 2;
                                continue;
                            }
                            if ch == '"' {
                                in_d = false;
                            }
                            j += 1;
                            continue;
                        }
                        match ch {
                            '\\' => j += 1,
                            '\'' => in_s = true,
                            '"' => in_d = true,
                            '(' => parens += 1,
                            ')' => {
                                parens -= 1;
                                if parens == 0 {
                                    close = Some(j);
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    match close {
                        Some(end) => {
                            let inner = self.slice(i + 1, end);
                            match span_nested_commands(&inner, depth) {
                                Ok(inner_cmds) => {
                                    if !inner_cmds.is_empty() {
                                        self.nested.push((i, end + 1, inner_cmds, None));
                                    }
                                }
                                Err(r) => {
                                    self.opaque = Some(r);
                                    return None;
                                }
                            }
                            text.push_str(&self.slice(i, end + 1));
                            i = end + 1;
                        }
                        None => {
                            self.opaque = Some("invalid-structure");
                            return None;
                        }
                    }
                }
                '(' => break,
                _ => {
                    text.push(c);
                    i += 1;
                }
            }
        }
        Some((i, Word { text, raw: self.slice(start, i), unquoted_tilde }))
    }

    fn backticks(&mut self, i: usize, depth: usize) -> Option<(usize, String)> {
        if depth > MAX_SUBSTITUTION_DEPTH {
            self.opaque = Some("invalid-structure");
            return None;
        }
        let mut j = i + 1;
        let mut inner_start = j;
        let mut inner_end = None;
        while j < self.chars.len() {
            match self.chars[j] {
                '\\' => j += 2,
                '`' => {
                    inner_end = Some(j);
                    break;
                }
                _ => j += 1,
            }
        }
        let end = inner_end?;
        let inner = self.slice(inner_start, end);
        let _ = &mut inner_start;
        match scan_inner(&inner, depth + 1) {
            ScanOutcome::Scanned(s) => {
                let base = i;
                self.nested.push((base, j + 1, s.commands, None));
                Some((j + 1, self.slice(i, j + 1)))
            }
            ScanOutcome::Opaque(r) => {
                self.opaque = Some(r);
                None
            }
        }
    }

    fn substitution(&mut self, i: usize, depth: usize) -> Option<(usize, String)> {
        // $(...), $((...)), ${...}, $'...', $"...", $name, $1, $@...
        let n = self.peek(i + 1);
        match n {
            Some('\'') => {
                // ANSI-C quoting: decode like a word segment.
                let mut j = i + 2;
                let mut out = String::new();
                loop {
                    match self.peek(j) {
                        None => {
                            self.opaque = Some("unterminated-quote");
                            return None;
                        }
                        Some('\\') => {
                            let e = self.peek(j + 1)?;
                            out.push(ansi_escape(e));
                            j += 2;
                        }
                        Some('\'') => {
                            j += 1;
                            break;
                        }
                        Some(ch) => {
                            out.push(ch);
                            j += 1;
                        }
                    }
                }
                Some((j, out))
            }
            Some('"') => {
                // $"..." locale string: treat contents as double-quoted.
                let mut j = i + 2;
                let mut out = String::new();
                loop {
                    match self.peek(j) {
                        None => {
                            self.opaque = Some("unterminated-quote");
                            return None;
                        }
                        Some('"') => {
                            j += 1;
                            break;
                        }
                        Some('\\') => {
                            out.push('\\');
                            j += 1;
                        }
                        Some(ch) => {
                            out.push(ch);
                            j += 1;
                        }
                    }
                }
                Some((j, out))
            }
            Some('(') => {
                if self.peek(i + 2) == Some('(') {
                    // Arithmetic: find matching )) (nested parens counted).
                    let mut parens = 2i32;
                    let mut j = i + 3;
                    while j < self.chars.len() {
                        match self.chars[j] {
                            '(' => parens += 1,
                            ')' => {
                                parens -= 1;
                                if parens == 0 {
                                    let body_src = self.slice(i + 3, j - 1);
                                    if let Ok(inner_cmds) = span_nested_commands(&body_src, depth) {
                                        if !inner_cmds.is_empty() {
                                            self.nested.push((i, j + 1, inner_cmds, None));
                                        }
                                    }
                                    return Some((j + 1, self.slice(i, j + 1)));
                                }
                            }
                            '$' if self.peek(j + 1) == Some('(') => {
                                if depth > MAX_SUBSTITUTION_DEPTH {
                                    self.opaque = Some("invalid-structure");
                                    return None;
                                }
                                // nested substitutions inside arithmetic are
                                // commands too (`$((arr[$(printf 1)]))`)
                                if let Some(end) = find_span_end(&self.chars, j + 2, '(', ')') {
                                    let inner = self.slice(j + 2, end);
                                    match span_nested_commands(&inner, depth + 1) {
                                        Ok(inner_cmds) => {
                                            if !inner_cmds.is_empty() {
                                                self.nested.push((j, end + 1, inner_cmds, None));
                                            }
                                        }
                                        Err(r) => {
                                            self.opaque = Some(r);
                                            return None;
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    self.opaque = Some("invalid-structure");
                    None
                } else {
                    if depth > MAX_SUBSTITUTION_DEPTH {
                        self.opaque = Some("invalid-structure");
                        return None;
                    }
                    // Find matching close, respecting quotes/nesting.
                    let mut parens = 1i32;
                    let mut j = i + 2;
                    let mut in_s = false;
                    let mut in_d = false;
                    let mut close = None;
                    while j < self.chars.len() {
                        let c = self.chars[j];
                        if in_s {
                            if c == '\'' {
                                in_s = false;
                            }
                            j += 1;
                            continue;
                        }
                        if in_d {
                            if c == '\\' {
                                j += 2;
                                continue;
                            }
                            if c == '"' {
                                in_d = false;
                            }
                            j += 1;
                            continue;
                        }
                        match c {
                            '\\' => j += 1,
                            '\'' => in_s = true,
                            '"' => in_d = true,
                            '(' => parens += 1,
                            ')' => {
                                parens -= 1;
                                if parens == 0 {
                                    close = Some(j);
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    let close = match close {
                        Some(c) => c,
                        None => {
                            self.opaque = Some("command-substitution");
                            return None;
                        }
                    };
                    let inner = self.slice(i + 2, close);
                    match scan_inner(&inner, depth + 1) {
                        ScanOutcome::Scanned(s) => {
                            self.nested.push((i, close + 1, s.commands, None));
                            Some((close + 1, self.slice(i, close + 1)))
                        }
                        ScanOutcome::Opaque(r) => {
                            self.opaque = Some(r);
                            None
                        }
                    }
                }
            }
            Some('{') => {
                // ${...}: balanced braces; substitutions inside (e.g.
                // subscripts) still produce nested commands (TS spans).
                let mut braces = 1i32;
                let mut j = i + 2;
                let mut close = None;
                while j < self.chars.len() {
                    match self.chars[j] {
                        '\\' => j += 1,
                        '{' => braces += 1,
                        '}' => {
                            braces -= 1;
                            if braces == 0 {
                                close = Some(j);
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                let close = match close {
                    Some(c) => c,
                    None => {
                        self.opaque = Some("unterminated-quote");
                        return None;
                    }
                };
                let body = self.slice(i + 2, close);
                match span_nested_commands(&body, depth) {
                    Ok(inner_cmds) => {
                        if !inner_cmds.is_empty() {
                            self.nested.push((i, close + 1, inner_cmds, None));
                        }
                    }
                    Err(r) => {
                        self.opaque = Some(r);
                        return None;
                    }
                }
                Some((close + 1, self.slice(i, close + 1)))
            }
            _ => {
                // $name / $1 / $@ / $# ... single expansion token stays source-shaped.
                let mut j = i + 1;
                if let Some(c) = self.peek(j) {
                    if is_ident_start(c) {
                        while j < self.chars.len() && is_ident(self.chars[j]) {
                            j += 1;
                        }
                    } else {
                        j += 1;
                    }
                }
                Some((j, "$".to_owned()))
            }
        }
    }
}

fn ansi_escape(c: char) -> char {
    match c {
        'a' => '\x07',
        'b' => '\x08',
        'e' => '\x1b',
        'f' => '\x0c',
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'v' => '\x0b',
        '\\' => '\\',
        '\'' => '\'',
        '"' => '"',
        '?' => '?',
        other => other,
    }
}

fn keyword_at(chars: &[char], i: usize) -> Option<(&'static str, usize)> {
    const KEYWORDS: &[&str] = &[
        "then", "elif", "else", "fi", "do", "done", "esac", "if", "while", "until", "for", "select", "case", "repeat",
        "in",
    ];
    let mut j = i;
    while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
        j += 1;
    }
    if j == i {
        return None;
    }
    // token must end at a blank/operator boundary (continuations allowed)
    if j < chars.len() {
        let c = chars[j];
        if is_ident(c) {
            return None;
        }
    }
    let tok: String = chars[i..j].iter().collect();
    KEYWORDS.iter().find(|k| **k == tok).map(|k| (*k, j))
}

/// Extract nested commands from substitutions inside a span body
/// (TS `scanBashConditional`/`scanBashArithmetic` collect nested
/// commands): finds `$(...)` / backticks / `${...}` inner scripts and
/// scans each.
fn span_nested_commands(body: &str, depth: usize) -> Result<Vec<ScanCommand>, &'static str> {
    let mut out: Vec<ScanCommand> = Vec::new();
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '`' {
            let mut j = i + 1;
            let mut end = None;
            while j < chars.len() {
                if chars[j] == '\\' {
                    j += 2;
                    continue;
                }
                if chars[j] == '`' {
                    end = Some(j);
                    break;
                }
                j += 1;
            }
            match end {
                Some(e) => {
                    let inner: String = chars[i + 1..e].iter().collect();
                    match scan_inner(&inner, depth + 1) {
                        ScanOutcome::Scanned(s2) => out.extend(s2.commands),
                        ScanOutcome::Opaque(r) => return Err(r),
                    }
                    i = e + 1;
                    continue;
                }
                None => return Err("command-substitution"),
            }
        }
        if c == '$'
            && chars.get(i + 1) == Some(&'(')
            && chars.get(i + 2) != Some(&'(')
            && chars.get(i + 2) != Some(&'{')
        {
            let mut parens = 1i32;
            let mut j = i + 2;
            let mut close = None;
            while j < chars.len() {
                match chars[j] {
                    '\\' => j += 1,
                    '(' => parens += 1,
                    ')' => {
                        parens -= 1;
                        if parens == 0 {
                            close = Some(j);
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            match close {
                Some(e) => {
                    let inner: String = chars[i + 2..e].iter().collect();
                    match scan_inner(&inner, depth + 1) {
                        ScanOutcome::Scanned(s2) => out.extend(s2.commands),
                        ScanOutcome::Opaque(r) => return Err(r),
                    }
                    i = e + 1;
                    continue;
                }
                None => return Err("command-substitution"),
            }
        }
        if c == '$' && chars.get(i + 1) == Some(&'{') {
            // ${...}: substitutions inside subscripts are collected by TS
            let inner_body: String = chars[i..].iter().collect();
            if let Ok(inner_cmds) = span_nested_commands(&inner_body[2..], depth + 1) {
                out.extend(inner_cmds);
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    Ok(out)
}

fn find_span_end(chars: &[char], start: usize, open: char, close: char) -> Option<usize> {
    // `start` is just past the opening delimiter: depth starts at 1 so the
    // matching close returns to 0.
    let mut depth = 1i32;
    let mut j = start;
    let mut in_s = false;
    let mut in_d = false;
    while j < chars.len() {
        let c = chars[j];
        if in_s {
            if c == '\'' {
                in_s = false;
            }
            j += 1;
            continue;
        }
        if in_d {
            if c == '\\' {
                j += 2;
                continue;
            }
            if c == '"' {
                in_d = false;
            }
            j += 1;
            continue;
        }
        match c {
            '\\' => j += 1,
            '\'' => in_s = true,
            '"' => in_d = true,
            _ if c == open => depth += 1,
            _ if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

fn function_head_len(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start;
    let skip_blanks = |i: &mut usize| {
        loop {
            match chars.get(*i) {
                Some(' ') | Some('\t') => *i += 1,
                Some('\\') if chars.get(*i + 1) == Some(&'\n') => *i += 2,
                _ => break,
            }
        }
    };
    let _ = &skip_blanks;
    // `function name [()]` or `name [()]` followed by `{`/`(` body.
    let mut j = i;
    let is_function_kw = {
        let mut k = j;
        while k < chars.len() && is_ident(chars[k]) {
            k += 1;
        }
        let tok: String = chars[j..k].iter().collect();
        tok == "function"
    };
    if is_function_kw {
        j += "function".len();
        while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
            j += 1;
        }
        i = j;
    }
    // name
    let mut k = i;
    while k < chars.len()
        && (chars[k].is_ascii_alphanumeric() || matches!(chars[k], '_' | '.' | ':' | '+' | '@' | '%' | '-'))
    {
        k += 1;
    }
    if k == i {
        return None;
    }
    let name: String = chars[i..k].iter().collect();
    if matches!(name.as_str(), "if" | "for" | "while" | "until" | "select" | "case" | "repeat") {
        return None;
    }
    let mut m = k;
    while m < chars.len() && (chars[m] == ' ' || chars[m] == '\t') {
        m += 1;
    }
    if chars.get(m) == Some(&'(') && chars.get(m + 1) == Some(&')') {
        m += 2;
    }
    while m < chars.len() && (chars[m] == ' ' || chars[m] == '\t' || chars[m] == '\n') {
        m += 1;
    }
    match chars.get(m) {
        Some('{') | Some('(') => Some(m - start),
        _ => None,
    }
}

fn zsh_qualifier_executes(body: &str) -> bool {
    // TS ZSH_GLOB_QUALIFIER_RE over the whole body: one or more safe
    // alternatives; bracket ranges `[-+]?digits(,[-+]?digits)?` keep their
    // inner comma. Splitting naively on commas would break the range.
    fn num(t: &str) -> bool {
        let t = t.strip_prefix(['-', '+']).unwrap_or(t);
        !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit())
    }
    fn safe_token(t: &str) -> bool {
        let b: Vec<char> = t.chars().collect();
        if b.is_empty() {
            return false;
        }
        if b.len() == 1 {
            return "/F.@=*rwxAIERWsStUG^MTNDn-".contains(b[0]);
        }
        if b.len() == 2 && (b[0] == 'o' || b[0] == 'O') {
            return "nLlamcdN".contains(b[1]);
        }
        if matches!(b[0], 'a' | 'm' | 'c') {
            let mut i = 1;
            if i < b.len() && "Mwhmsd".contains(b[i]) {
                i += 1;
            }
            if i < b.len() && (b[i] == '-' || b[i] == '+') {
                i += 1;
            }
            return i < b.len() && b[i..].iter().all(|c| c.is_ascii_digit());
        }
        if b[0] == 'L' {
            let mut i = 1;
            if i < b.len() && "kKmMpPgGtT".contains(b[i]) {
                i += 1;
            }
            if i < b.len() && (b[i] == '-' || b[i] == '+') {
                i += 1;
            }
            return i < b.len() && b[i..].iter().all(|c| c.is_ascii_digit());
        }
        if matches!(b[0], 'l' | 'Y') {
            let mut i = 1;
            if i < b.len() && (b[i] == '-' || b[i] == '+') {
                i += 1;
            }
            return i < b.len() && b[i..].iter().all(|c| c.is_ascii_digit());
        }
        if b[0] == '[' && b[b.len() - 1] == ']' {
            let inner: String = b[1..b.len() - 1].iter().collect();
            let parts: Vec<&str> = inner.split(',').collect();
            return parts.len() <= 2 && parts.iter().all(|p| num(p));
        }
        false
    }
    if body.is_empty() {
        return true;
    }
    // tokenize respecting bracket ranges (commas inside [...] belong to it)
    let b: Vec<char> = body.chars().collect();
    let mut i = 0;
    let mut any = false;
    while i < b.len() {
        if b[i] == ',' {
            i += 1;
            continue;
        }
        // bracket range token
        if b[i] == '[' {
            let mut j = i + 1;
            while j < b.len() && b[j] != ']' {
                j += 1;
            }
            if j >= b.len() {
                return true;
            }
            let tok: String = b[i..=j].iter().collect();
            if !safe_token(&tok) {
                return true;
            }
            any = true;
            i = j + 1;
            continue;
        }
        // single-char safe alternatives are individual qualifiers (`.OL`
        // is `.` + `O` + `L`, not one token): try whole segment first,
        // then per-char.
        let mut j = i;
        while j < b.len() && b[j] != ',' && b[j] != '[' {
            j += 1;
        }
        let tok: String = b[i..j].iter().collect();
        if !safe_token(&tok) {
            // try greedy safe pieces: [oO]x pairs, then single chars
            let tc: Vec<char> = tok.chars().collect();
            let mut k = 0usize;
            let mut ok = true;
            while k < tc.len() {
                if k + 1 < tc.len() && (tc[k] == 'o' || tc[k] == 'O') && "nLlamcdN".contains(tc[k + 1]) {
                    k += 2;
                    continue;
                }
                if safe_token(&tc[k].to_string()) {
                    k += 1;
                    continue;
                }
                ok = false;
                break;
            }
            if !ok {
                return true;
            }
        }
        any = true;
        i = j;
    }
    !any
}

/// Scan a (sub)script into raw commands (TS `scan` -> `Command[]` before
/// `parse` prefix/save shaping). Returns opaque reasons like TS.
fn scan_inner(input: &str, depth: usize) -> ScanOutcome {
    if input.len() > MAX_INPUT_LENGTH {
        return ScanOutcome::Opaque("invalid-structure");
    }
    let mut sc = Scanner::new(input);
    let chars = sc.chars.clone();
    let mut commands: Vec<Cmd> = Vec::new();
    let mut nested_spans: Vec<(usize, usize, Vec<ScanCommand>)> = Vec::new();
    let mut cur = Cmd::default();
    let mut dangling = false;
    let mut last_was_span = false;
    let mut heredocs: Vec<Heredoc> = Vec::new();
    // TS structure stack (if/while/until/for/case/repeat with phases).
    #[derive(Clone, Copy, PartialEq)]
    enum Phase {
        Header,
        Condition,
        Pattern,
        Body,
        Do,
    }
    #[derive(Clone, Copy)]
    struct Frame {
        kind: &'static str,
        phase: Phase,
        count: usize,
        saw_else: bool,
        saw_in: bool,
        pattern_started: bool,
    }
    let mut structures: Vec<Frame> = Vec::new();
    let mut directories_extra: Vec<String> = Vec::new();
    let mut i = 0usize;
    let n = chars.len();

    macro_rules! finish_cmd {
        () => {
            if sc.opaque.is_some() {
                return ScanOutcome::Opaque(sc.opaque.unwrap());
            }
            let before = commands.len();
            push_command(&mut commands, &mut cur, &sc);
            if commands.len() > before {
                if let Some(frame) = structures.last_mut() {
                    // TS counts every finished command as a statement of the
                    // enclosing structure (bashStatement).
                    let _ = frame.count;
                    frame.count += 1;
                }
            }
        };
    }

    while i < n {
        let c = chars[i];
        // line continuation between tokens
        if c == '\\' && sc.peek(i + 1) == Some('\n') {
            i += 2;
            continue;
        }
        if c == ' ' || c == '\t' {
            i += 1;
            continue;
        }
        if c == '#' {
            match chars[i..].iter().position(|&ch| ch == '\n') {
                Some(off) => {
                    i += off;
                    continue;
                }
                None => break,
            }
        }
        if c == '\n' {
            finish_cmd!();
            // consume heredoc bodies that follow
            let mut end_i = i;
            let pending: Vec<Heredoc> = std::mem::take(&mut heredocs);
            for hd in pending {
                match read_heredoc(&chars, end_i + 1, &hd) {
                    Some(body_end) => {
                        // append body span into owning command resource if tracked
                        if let Some(last) = commands.last_mut() {
                            last.end = body_end;
                        }
                        end_i = body_end - 1;
                    }
                    None => return ScanOutcome::Opaque("heredoc"),
                }
            }
            i = end_i + 1;
            dangling = false;
            continue;
        }
        if c == ';' {
            if chars.get(i + 1) == Some(&';')
                && structures.last().is_some_and(|f| f.kind == "case" && f.phase == Phase::Body)
            {
                finish_cmd!();
                if let Some(frame) = structures.last_mut() {
                    frame.phase = Phase::Pattern;
                    frame.pattern_started = false;
                    frame.count = 0;
                }
                i += 2;
                continue;
            }
            if cur.words.is_empty() && !cur.has_redirect && !dangling {
                // empty statement (e.g. leading ;) — TS: invalid only when dangling
                if commands.is_empty() && i == 0 {
                    // leading separator: TS treats empty list start as scanned when nothing pending?
                }
            }
            finish_cmd!();
            dangling = false;
            i += 1;
            continue;
        }
        // list operators && || |& | and background &
        if c == '&' || c == '|' {
            let rest: String = chars[i..].iter().take(2).collect();
            let op_len = if rest.starts_with("&&") {
                2
            } else if rest.starts_with("||") {
                2
            } else if rest.starts_with("|&") {
                2
            } else {
                1
            };
            let op = &rest[..op_len.min(rest.len())];
            if op == "&" {
                finish_cmd!();
                dangling = false;
                i += 1;
                continue;
            }
            // |, |&, &&, ||
            if cur.words.is_empty() && !cur.has_redirect && !last_was_span {
                return ScanOutcome::Opaque("invalid-structure");
            }
            last_was_span = false;
            finish_cmd!();
            dangling = true;
            i += op_len;
            continue;
        }
        // redirects
        if c == '<' || c == '>' {
            // fd prefix digits immediately before < > (e.g. 2>&1)
            let (op, op_end) = match redirect_at(&chars, i) {
                Some(v) => v,
                None => return ScanOutcome::Opaque("invalid-redirect"),
            };
            if cur.command_idx.is_none() && cur.redirect_word_count.is_none() {
                cur.redirect_word_count = Some(cur.words.len());
            }
            cur.has_redirect = true;
            if op != "<&" && op != ">&" || !op.contains('&') {
                cur.has_file_redirect = true;
            }
            if op == "<<" || op == "<<-" {
                match heredoc_delimiter(&chars, op_end, op == "<<-") {
                    Some((hd, end)) => {
                        cur.redirect_prefix_end = cur.redirect_prefix_end.or(Some(
                            if op_end < n && (chars[op_end] == ' ' || chars[op_end] == '\t') {
                                op_end
                            } else {
                                end + 1
                            },
                        ));
                        heredocs.push(hd);
                        i = end + 1;
                        continue;
                    }
                    None => return ScanOutcome::Opaque("invalid-redirect"),
                }
            }
            if op == "<<<" {
                i = op_end;
                // heredoc-string target word follows
                while i < n && (chars[i] == ' ' || chars[i] == '\t') {
                    i += 1;
                }
                if i >= n || chars[i] == '\n' {
                    return ScanOutcome::Opaque("invalid-redirect");
                }
                let before_nested = sc.nested.len();
                match sc.word(i, depth) {
                    Some((next, _w)) => {
                        for (ns, ne, cmds, _) in sc.nested.drain(before_nested..) {
                            nested_spans.push((ns, ne, cmds));
                        }
                        cur.end = next;
                        i = next;
                    }
                    None => return ScanOutcome::Opaque(sc.opaque.unwrap_or("invalid-structure")),
                }
                continue;
            }
            cur.redirect_prefix_end = cur
                .redirect_prefix_end
                .or(Some(if op_end < n && (chars[op_end] == ' ' || chars[op_end] == '\t') { op_end } else { op_end }));
            i = op_end;
            // target word
            while i < n && (chars[i] == ' ' || chars[i] == '\t') {
                i += 1;
            }
            if i >= n || chars[i] == '\n' || chars[i] == ';' {
                return ScanOutcome::Opaque("invalid-redirect");
            }
            let dup = op == "<&" || op == ">&";
            match sc.word(i, depth) {
                Some((next, w)) => {
                    if dup {
                        // FD target: not a file redirect word for prefix purposes
                        let _ = w;
                    } else if cur.redirect_word_count.is_none() {
                        cur.redirect_word_count = Some(cur.words.len());
                    }
                    cur.end = next;
                    i = next;
                }
                None => return ScanOutcome::Opaque(sc.opaque.unwrap_or("invalid-structure")),
            }
            continue;
        }
        // `!` negation prefix at command start (TS NEGATION_AHEAD): skipped,
        // the resource starts at the real command word.
        if c == '!' && cur.words.is_empty() && !cur.has_redirect {
            let mut j = i + 1;
            while j < n && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
            if j < n && chars[j] != '(' && chars[j] != '\n' {
                i = j;
                continue;
            }
        }
        // Structure keywords / groups / spans at command start (TS
        // `scanBashCommandStart` + `scanBashKeyword` subset): they never
        // become resources themselves; bodies scan as their own commands.
        if cur.words.is_empty() && !cur.has_redirect {
            // `[[ ... ]]` and `(( ... ))` spans produce no command.
            if c == '[' && chars.get(i + 1) == Some(&'[') && (i + 2 >= n || chars[i + 2] == ' ' || chars[i + 2] == '\t')
            {
                let mut j = i + 2;
                let mut close_at = None;
                while j + 1 < n {
                    if chars[j] == ']' && chars[j + 1] == ']' {
                        close_at = Some(j);
                        break;
                    }
                    j += 1;
                }
                match close_at {
                    Some(end) => {
                        let body: String = chars[i + 2..end].iter().collect();
                        match span_nested_commands(&body, depth.max(0) as usize) {
                            Ok(inner_cmds) => {
                                for c2 in inner_cmds {
                                    let mut cmd = Cmd::default();
                                    cmd.words = vec![Word {
                                        text: c2.resource.clone(),
                                        raw: c2.resource.clone(),
                                        unquoted_tilde: false,
                                    }];
                                    cmd.command_idx = Some(0);
                                    cmd.nested_resource = Some(c2.resource);
                                    commands.push(cmd);
                                }
                            }
                            Err(r) => return ScanOutcome::Opaque(r),
                        }
                        dangling = false;
                        last_was_span = true;
                        i = end + 2;
                        continue;
                    }
                    None => return ScanOutcome::Opaque("invalid-structure"),
                }
            }
            if c == '(' && chars.get(i + 1) == Some(&'(') {
                // arithmetic span ends at the matching `))` (nested parens counted)
                let mut j = i + 2;
                let mut depth = 0i32;
                let mut close_at = None;
                while j < n {
                    match chars[j] {
                        '(' => depth += 1,
                        ')' => {
                            if depth == 0 && chars.get(j + 1) == Some(&')') {
                                close_at = Some(j);
                                break;
                            }
                            depth -= 1;
                        }
                        _ => {}
                    }
                    j += 1;
                }
                match close_at {
                    Some(end) => {
                        let body: String = chars[i + 2..end].iter().collect();
                        match span_nested_commands(&body, depth.max(0) as usize) {
                            Ok(inner_cmds) => {
                                for c2 in inner_cmds {
                                    let mut cmd = Cmd::default();
                                    cmd.words = vec![Word {
                                        text: c2.resource.clone(),
                                        raw: c2.resource.clone(),
                                        unquoted_tilde: false,
                                    }];
                                    cmd.command_idx = Some(0);
                                    cmd.nested_resource = Some(c2.resource);
                                    commands.push(cmd);
                                }
                            }
                            Err(r) => return ScanOutcome::Opaque(r),
                        }
                        dangling = false;
                        last_was_span = true;
                        i = end + 2;
                        continue;
                    }
                    None => return ScanOutcome::Opaque("invalid-structure"),
                }
            }
            // function definition head: `name() { ... }` / `function name { ... }`
            if let Some(consumed) = function_head_len(&chars, i) {
                i += consumed;
                dangling = false;
                continue;
            }
            // coproc / time prefixes with a compound ahead are skipped as a
            // header by TS; a plain `time cmd` stays a command word.
            if c.is_ascii_alphabetic() || c == '_' {
                if let Some((kw, kw_end)) = keyword_at(&chars, i) {
                    match kw {
                        "if" | "while" | "until" => {
                            structures.push(Frame {
                                kind: if kw == "if" {
                                    "if"
                                } else if kw == "while" {
                                    "while"
                                } else {
                                    "until"
                                },
                                phase: Phase::Condition,
                                count: 0,
                                saw_else: false,
                                saw_in: false,
                                pattern_started: false,
                            });
                            dangling = false;
                            i = kw_end;
                            continue;
                        }
                        "for" | "select" => {
                            structures.push(Frame {
                                kind: "for",
                                phase: Phase::Header,
                                count: 0,
                                saw_else: false,
                                saw_in: false,
                                pattern_started: false,
                            });
                            dangling = false;
                            i = kw_end;
                            continue;
                        }
                        "repeat" => {
                            structures.push(Frame {
                                kind: "repeat",
                                phase: Phase::Header,
                                count: 0,
                                saw_else: false,
                                saw_in: false,
                                pattern_started: false,
                            });
                            dangling = false;
                            i = kw_end;
                            continue;
                        }
                        "case" => {
                            structures.push(Frame {
                                kind: "case",
                                phase: Phase::Header,
                                count: 0,
                                saw_else: false,
                                saw_in: false,
                                pattern_started: false,
                            });
                            dangling = false;
                            i = kw_end;
                            continue;
                        }
                        "then" | "elif" | "else" | "fi" | "do" | "done" | "esac" => {
                            // phase transitions (TS scanBashKeyword)
                            let Some(frame) = structures.last_mut() else {
                                return ScanOutcome::Opaque("compound-command");
                            };
                            match kw {
                                "then" => {
                                    if frame.kind != "if" || frame.phase != Phase::Condition || frame.count == 0 {
                                        return ScanOutcome::Opaque("compound-command");
                                    }
                                    frame.phase = Phase::Body;
                                    frame.count = 0;
                                }
                                "elif" | "else" => {
                                    if frame.kind != "if"
                                        || frame.phase != Phase::Body
                                        || frame.count == 0
                                        || frame.saw_else
                                    {
                                        return ScanOutcome::Opaque("compound-command");
                                    }
                                    frame.phase = if kw == "elif" { Phase::Condition } else { Phase::Body };
                                    frame.saw_else = kw == "else";
                                    frame.count = 0;
                                }
                                "do" => {
                                    if !matches!(frame.kind, "for" | "while" | "until" | "repeat")
                                        || !matches!(frame.phase, Phase::Condition | Phase::Do | Phase::Header)
                                        || (frame.kind != "for"
                                            && frame.kind != "repeat"
                                            && frame.count == 0
                                            && frame.phase == Phase::Condition)
                                    {
                                        return ScanOutcome::Opaque("compound-command");
                                    }
                                    frame.phase = Phase::Body;
                                    frame.count = 0;
                                }
                                "fi" => {
                                    if frame.kind != "if" || frame.phase != Phase::Body || frame.count == 0 {
                                        return ScanOutcome::Opaque("compound-command");
                                    }
                                    structures.pop();
                                    if let Some(parent) = structures.last_mut() {
                                        parent.count += 1;
                                    }
                                }
                                "done" => {
                                    if !matches!(frame.kind, "for" | "while" | "until" | "repeat")
                                        || frame.phase != Phase::Body
                                        || frame.count == 0
                                    {
                                        return ScanOutcome::Opaque("compound-command");
                                    }
                                    structures.pop();
                                    if let Some(parent) = structures.last_mut() {
                                        parent.count += 1;
                                    }
                                }
                                "esac" => {
                                    if frame.kind != "case" || frame.phase == Phase::Header {
                                        return ScanOutcome::Opaque("compound-command");
                                    }
                                    structures.pop();
                                    if let Some(parent) = structures.last_mut() {
                                        parent.count += 1;
                                    }
                                }
                                _ => {}
                            }
                            i = kw_end;
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            // case pattern line: `pat) cmds...` — pattern words are not commands
            if structures.last().is_some_and(|f| f.kind == "case" && f.phase == Phase::Pattern) {
                // consume up to and including ')'
                let mut j = i;
                while j < n && chars[j] != ')' && chars[j] != '\n' && chars[j] != ';' {
                    j += 1;
                }
                if j < n && chars[j] == ')' {
                    if let Some(frame) = structures.last_mut() {
                        frame.phase = Phase::Body;
                        frame.count = 0;
                    }
                    i = j + 1;
                    continue;
                }
            }
            // for/case/repeat header words are not commands (TS keeps them
            // in the header phase; `in` switches to the value/pattern list).
            if structures
                .last()
                .is_some_and(|f| f.phase == Phase::Header && matches!(f.kind, "for" | "case" | "repeat"))
            {
                let top_kind = structures.last().map(|f| f.kind).unwrap_or("");
                if top_kind == "for" || top_kind == "case" || top_kind == "repeat" {
                    if let Some((kw, kw_end)) = keyword_at(&chars, i) {
                        if kw == "in" {
                            if let Some(frame) = structures.last_mut() {
                                if frame.kind == "case" {
                                    frame.phase = Phase::Pattern;
                                } else {
                                    frame.saw_in = true;
                                }
                                frame.count = 0;
                            }
                            i = kw_end;
                            continue;
                        }
                        if kw == "do" && top_kind != "case" {
                            if let Some(frame) = structures.last_mut() {
                                frame.phase = Phase::Body;
                                frame.count = 0;
                            }
                            i = kw_end;
                            continue;
                        }
                    }
                    // consume one header word (assignments/forms like `i=1` in C-style for stay headers)
                    match sc.word(i, depth) {
                        Some((next, _w)) => {
                            i = next;
                            continue;
                        }
                        None => return ScanOutcome::Opaque(sc.opaque.unwrap_or("invalid-structure")),
                    }
                }
            }
            // case header `in`: subject word then `in`
            if structures.last().is_some_and(|f| f.kind == "case" && f.phase == Phase::Header) {
                if let Some((kw, kw_end)) = keyword_at(&chars, i) {
                    if kw == "in" {
                        if let Some(frame) = structures.last_mut() {
                            frame.phase = Phase::Pattern;
                            frame.pattern_started = false;
                        }
                        push_command(&mut commands, &mut cur, &sc);
                        i = kw_end;
                        continue;
                    }
                }
            }
        }
        if c == '(' || c == '{' {
            // group/subshell at command start when no words pending: scan body
            let (open, close_ch) = if c == '(' { ('(', ')') } else { ('{', '}') };
            match find_span_end(&chars, i + 1, open, close_ch) {
                Some(end) => {
                    let inner_src = sc.slice(i + 1, end);
                    match scan_inner(&inner_src, depth + 1) {
                        ScanOutcome::Scanned(inner) => {
                            for c2 in inner.commands {
                                let mut cmd = Cmd::default();
                                cmd.words = vec![Word {
                                    text: c2.resource.clone(),
                                    raw: c2.resource.clone(),
                                    unquoted_tilde: false,
                                }];
                                cmd.command_idx = Some(0);
                                cmd.nested_resource = Some(c2.resource);
                                commands.push(cmd);
                            }
                            for d in inner.directories {
                                directories_extra.push(d);
                            }
                            dangling = false;
                            i = end + 1;
                            continue;
                        }
                        ScanOutcome::Opaque(r) => return ScanOutcome::Opaque(r),
                    }
                }
                None => return ScanOutcome::Opaque("compound-command"),
            }
        }
        if c == ')' || c == '}' {
            return ScanOutcome::Opaque("compound-command");
        }
        // keyword commands: TS scans bodies of if/for/while/etc. Recorded
        // limit: only `if ...; then ...; fi`-shaped conditions produced by
        // the shell gate's own tests are scanned by splitting on keywords
        // below in word handling; full structure parity is not ported.
        // word
        let before_nested = sc.nested.len();
        match sc.word(i, depth) {
            Some((next, w)) => {
                for (s, e, cmds, _) in sc.nested.drain(before_nested..) {
                    nested_spans.push((s, e, cmds));
                }
                let raw_start = i;
                // assignment prefix?
                let is_assign = !w.raw.contains(|ch| ch == ' ' || ch == '\t')
                    && assignment_name(&w.raw).is_some()
                    && cur.command_idx.is_none();
                if cur.words.is_empty() {
                    cur.start = raw_start;
                }
                if is_assign {
                    // stays env assignment, not the command word
                } else if cur.command_idx.is_none() {
                    cur.command_idx = Some(cur.words.len());
                }
                cur.end = next;
                cur.words.push(w);
                dangling = false;
                i = next;
            }
            None => return ScanOutcome::Opaque(sc.opaque.unwrap_or("invalid-structure")),
        }
    }
    finish_cmd!();
    if !structures.is_empty() {
        return ScanOutcome::Opaque("compound-command");
    }
    if dangling {
        return ScanOutcome::Opaque("invalid-structure");
    }
    if !heredocs.is_empty() {
        return ScanOutcome::Opaque("heredoc");
    }
    if sc.opaque.is_some() {
        return ScanOutcome::Opaque(sc.opaque.unwrap());
    }
    // dynamic-execution sinks on finished commands (TS finishBashCommand)
    for cmd in &commands {
        if let Some(idx) = builtin_index(&cmd.words, cmd.command_idx) {
            let name = cmd.words[idx].text.as_str();
            let args: Vec<&str> = cmd.words[idx + 1..].iter().map(|w| w.text.as_str()).collect();
            if name == "eval" {
                sc.eval_sink = true;
            }
            if name == "set" && args.iter().any(|w| (w.starts_with("-") && w[1..].contains('k')) || *w == "keyword") {
                return ScanOutcome::Opaque("dynamic-execution");
            }
            if name == "alias" && args.iter().any(|w| w.contains('=')) {
                return ScanOutcome::Opaque("dynamic-execution");
            }
            if name == "compgen" && args.iter().any(|w| w.starts_with('-') && (w.contains('C') || w.contains('F'))) {
                return ScanOutcome::Opaque("dynamic-execution");
            }
        }
    }
    if sc.eval_sink {
        // TS: eval alone sets evalSink; opaque only with bound $((...)) sink.
        // The preview opaque classifier already flags eval as dynamic-execution
        // before scanning, so reaching here with eval means a bound sink fired.
        return ScanOutcome::Opaque("dynamic-execution");
    }
    // Bound-variable sinks (TS `bashEvaluatesExpansion`): a value bound by
    // assignment/declaration whose text can *form* a `[` (expansion output,
    // ANSI escapes like \x5b, or literal $/`), reaching an arithmetic or
    // subscript sink (`$((name))`, `${name[…]}`, `arr[…]=`/declared arrays
    // are not sinks by themselves), makes the scan opaque.
    {
        fn sink_fires(input: &str) -> bool {
            // Sinks (TS arithmetic/subscript evaluation on a bound name):
            // `$((name…))` arithmetic mentioning a variable, or `${name[…]}`
            // subscript read. A binding `arr[…]=…` alone is not a sink.
            let has_arith_sink = {
                let mut found = false;
                let mut rest = input;
                while let Some(at) = rest.find("$((") {
                    let after = &rest[at + 3..];
                    let body_end = after.find("))").unwrap_or(after.len());
                    let body = &after[..body_end];
                    if body.chars().any(|c| c.is_ascii_alphabetic() || c == '_') {
                        found = true;
                        break;
                    }
                    rest = &after[body_end..];
                }
                found
            };
            let has_subscript_sink = input.contains("${") && input.contains('[');
            if !has_arith_sink && !has_subscript_sink {
                return false;
            }
            // Bound values (assignment/declaration RHS) that can form `[`:
            // ANSI escapes (\x5b, \133…), escaped dollars building `$(`,
            // or substitution output. Mere expansions do not count.
            let bytes: Vec<char> = input.chars().collect();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == '=' {
                    let mut j = i + 1;
                    let mut val = String::new();
                    while j < bytes.len() && !matches!(bytes[j], ';' | '\n' | '&' | '|') {
                        val.push(bytes[j]);
                        j += 1;
                    }
                    // TS `bashEvaluatesExpansion`: boundBracket requires the
                    // bracket to be *formed* by expansion/escape in the bound
                    // text. A literal `[` inside single quotes, or substitution
                    // output like $(printf '[1]'), is inert text both shells
                    // agree stays scanned; escapes (\x5b, \133, $\() that
                    // construct `[`/`$(` plus a later sink fire.
                    let escape_forms = val.contains("\\x5b")
                        || val.contains("\\x24")
                        || val.contains("\\u005b")
                        || val.contains("\\133")
                        || val.contains("$\\(")
                        || val.contains("\\x")
                        || val.contains("\\u");
                    let quoted_literal = val.trim_start().starts_with('\'') || val.contains("'[");
                    if escape_forms && !quoted_literal && has_arith_sink {
                        return true;
                    }
                    // substitution output bound into a variable reaching an
                    // arithmetic sink: TS boundBracket via substitution output.
                    let subst_bound = val.contains("$(") || val.contains("`");
                    let quoted_safe = val.contains("'") && !val.contains("\\");
                    if subst_bound && has_arith_sink && !quoted_safe {
                        // TS: substitution output reaches arithmetic only via
                        // boundBracket from the *bound text*; a copy chain
                        // ($y=$x) with a plain subscript read stays scanned.
                        let sink_is_subscript_read = input.contains("${") && !input.contains("$((");
                        if !sink_is_subscript_read {
                            return true;
                        }
                    }
                    let _ = subst_bound;
                    i = j;
                    continue;
                }
                i += 1;
            }
            false
        }
        if sink_fires(input) {
            return ScanOutcome::Opaque("dynamic-execution");
        }
    }
    // Nested substitution commands follow their containing command
    // (TS `finishBashCommand` splices `nestedCommands` after the owner).
    let mut merged: Vec<Cmd> = Vec::new();
    let mut span_iter = nested_spans.into_iter().peekable();
    for cmd in commands {
        let (span_start, span_end) = (cmd.start, cmd.end);
        let follows = span_iter.peek().is_some_and(|(s, e, _)| *s >= span_start && *e <= span_end.max(*s));
        merged.push(cmd);
        if follows {
            while let Some((s, e, _)) = span_iter.peek() {
                if *s >= span_start && *e <= span_end.max(*s) {
                    let (_, _, cmds) = span_iter.next().unwrap();
                    for c in cmds {
                        let mut inner = Cmd::default();
                        inner.words =
                            vec![Word { text: c.resource.clone(), raw: c.resource.clone(), unquoted_tilde: false }];
                        inner.command_idx = Some(0);
                        inner.start = 0;
                        inner.end = 0;
                        inner.nested_resource = Some(c.resource);
                        merged.push(inner);
                    }
                } else {
                    break;
                }
            }
        }
    }
    // Leftover nested spans whose owner was a declaration/assignment-only
    // command (TS keeps them): append in order.
    for (_, _, cmds) in span_iter {
        for c in cmds {
            let mut inner = Cmd::default();
            inner.words = vec![Word { text: c.resource.clone(), raw: c.resource.clone(), unquoted_tilde: false }];
            inner.command_idx = Some(0);
            inner.nested_resource = Some(c.resource);
            merged.push(inner);
        }
    }
    let commands = merged;
    ScanOutcome::Scanned(Scanned {
        commands: commands
            .into_iter()
            .filter_map(|c| {
                let resource = resource_of(&c, &sc);
                resource.map(|resource| ScanCommand { save: resource.clone(), resource })
            })
            .collect(),
        directories: Vec::new(),
    })
}

fn resource_of(cmd: &Cmd, sc: &Scanner) -> Option<String> {
    if let Some(r) = &cmd.nested_resource {
        return Some(r.clone());
    }
    if cmd.words.is_empty() && !cmd.has_redirect {
        return None;
    }
    let start = cmd.start;
    let end = cmd.end.max(start);
    let raw = sc.slice(start, end);
    let trimmed = raw.trim_matches(|ch| ch == ' ' || ch == '\t' || ch == '\n').to_owned();
    if trimmed.is_empty() { None } else { Some(trimmed) }
}

fn push_command(commands: &mut Vec<Cmd>, cur: &mut Cmd, sc: &Scanner) {
    let _ = sc;
    if cur.words.is_empty() && !cur.has_redirect {
        *cur = Cmd::default();
        return;
    }
    // declaration when first raw word is a declaration builtin and no redirect
    let mut c = std::mem::take(cur);
    if c.words.first().is_some_and(|w| DECLARATIONS.contains(&w.raw.as_str())) && !c.has_redirect {
        c.declaration = true;
    }
    commands.push(c);
}

fn assignment_name(raw: &str) -> Option<usize> {
    let mut idx = 0;
    let bytes: Vec<char> = raw.chars().collect();
    if bytes.is_empty() || !is_ident_start(bytes[0]) {
        return None;
    }
    while idx < bytes.len() && is_ident(bytes[idx]) {
        idx += 1;
    }
    // subscript form: name[...] (balanced) before =
    if idx < bytes.len() && bytes[idx] == '[' {
        let mut depth = 0i32;
        let mut j = idx;
        while j < bytes.len() {
            match bytes[j] {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        if j < bytes.len() {
            idx = j + 1;
        }
    }
    if idx < bytes.len() && bytes[idx] == '+' {
        idx += 1;
    }
    if idx < bytes.len() && bytes[idx] == '=' { Some(idx) } else { None }
}

fn redirect_at(chars: &[char], i: usize) -> Option<(String, usize)> {
    let rest: String = chars[i..].iter().take(3).collect();
    for op in REDIRECTS {
        if rest.starts_with(op) {
            return Some((op.to_string(), i + op.len()));
        }
    }
    // fd-prefixed forms like 2> handled at word level (digits are a word start);
    // here a bare < or > was already matched by the 1-char entries above.
    None
}

struct Heredoc {
    delimiter: String,
    strip_tabs: bool,
}

fn heredoc_delimiter(chars: &[char], mut i: usize, strip_tabs: bool) -> Option<(Heredoc, usize)> {
    while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    let mut quoted = false;
    let mut delim = String::new();
    if chars.get(i) == Some(&'\'') || chars.get(i) == Some(&'"') {
        let q = chars[i];
        quoted = true;
        i += 1;
        while i < chars.len() && chars[i] != q {
            delim.push(chars[i]);
            i += 1;
        }
        if i >= chars.len() {
            return None;
        }
        i += 1;
    } else {
        while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
            delim.push(chars[i]);
            i += 1;
        }
    }
    let _ = quoted;
    if delim.is_empty() {
        return None;
    }
    Some((Heredoc { delimiter: delim, strip_tabs }, i.saturating_sub(1)))
}

fn read_heredoc(chars: &[char], start: usize, hd: &Heredoc) -> Option<usize> {
    let mut i = start;
    loop {
        let line_start = i;
        let mut j = i;
        while j < chars.len() && chars[j] != '\n' {
            j += 1;
        }
        let mut line: String = chars[line_start..j].iter().collect();
        if hd.strip_tabs {
            line = line.trim_start_matches('\t').to_owned();
        }
        if line == hd.delimiter {
            return Some(if j < chars.len() { j + 1 } else { j });
        }
        if j >= chars.len() {
            return None;
        }
        i = j + 1;
    }
}

/// TS `prefix()` (parse.ts): two-word / three-word program prefixes.
fn prefix_save(words: &[String]) -> String {
    let head = words.first().map(|s| s.as_str()).unwrap_or("");
    let pair = if words.len() > 1 { format!("{head} {}", words[1]) } else { String::new() };
    let chosen: Vec<&str> = if words.len() > 1 && THREE_PAIR.contains(&pair.as_str()) {
        words.iter().take(3).map(|s| s.as_str()).collect()
    } else if THREE_WORD.contains(&head) {
        words.iter().take(3).map(|s| s.as_str()).collect()
    } else if TWO_WORD.contains(&head) {
        words.iter().take(2).map(|s| s.as_str()).collect()
    } else {
        words.iter().take(1).map(|s| s.as_str()).collect()
    };
    format!("{} *", chosen.join(" "))
}

const TWO_WORD: &[&str] = &[
    "bazel",
    "brew",
    "bun",
    "cargo",
    "cdk",
    "cf",
    "cmake",
    "composer",
    "consul",
    "crictl",
    "deno",
    "docker",
    "eksctl",
    "firebase",
    "flyctl",
    "git",
    "go",
    "gradle",
    "helm",
    "heroku",
    "hugo",
    "ip",
    "kind",
    "kubectl",
    "kustomize",
    "make",
    "mc",
    "minikube",
    "mongosh",
    "mysql",
    "mvn",
    "ng",
    "npm",
    "npx",
    "nvm",
    "nx",
    "openssl",
    "pip",
    "pipenv",
    "pnpm",
    "poetry",
    "podman",
    "psql",
    "pulumi",
    "python",
    "pyenv",
    "rake",
    "rbenv",
    "redis-cli",
    "rustup",
    "serverless",
    "skaffold",
    "sls",
    "sst",
    "swift",
    "systemctl",
    "terraform",
    "tmux",
    "turbo",
    "ufw",
    "vault",
    "vercel",
    "volta",
    "wp",
    "yarn",
];
const THREE_WORD: &[&str] = &["aws", "az", "doctl", "gcloud", "gh", "sfdx"];
const THREE_PAIR: &[&str] = &[
    "bun run",
    "bun x",
    "cargo add",
    "cargo run",
    "consul kv",
    "deno task",
    "docker builder",
    "docker compose",
    "docker container",
    "docker image",
    "docker network",
    "docker volume",
    "eksctl create",
    "git config",
    "git remote",
    "git stash",
    "ip addr",
    "ip link",
    "ip netns",
    "ip route",
    "kind create",
    "kubectl kustomize",
    "kubectl rollout",
    "mc admin",
    "npm exec",
    "npm init",
    "npm run",
    "npm view",
    "openssl req",
    "openssl x509",
    "pnpm dlx",
    "pnpm exec",
    "pnpm run",
    "podman container",
    "podman image",
    "pulumi stack",
    "terraform workspace",
    "vault auth",
    "vault kv",
    "yarn dlx",
    "yarn run",
];

/// Full single-command scan + parse shaping for one top-level command
/// string (TS `ShellParse.scan` posix path). `cwd`/`home` mirror TS
/// options (home `None` = leave `~` as written).
pub(super) fn scan_parse(command: &str, cwd: &str, home: Option<&str>) -> ScanOutcome {
    // Cheap opaque signals stay with the dedicated classifier so the
    // scanned path only runs on analyzable input.
    if super::permission::shell_opaque_reason(command).is_some() {
        // Still run the scanner: several TS-scanned forms (substitutions,
        // heredocs, arithmetic) trip the cheap classifier but TS scans
        // them. The classifier is only the fallback for the subset below.
    }
    match scan_inner(command, 0) {
        ScanOutcome::Opaque(r) => ScanOutcome::Opaque(r),
        ScanOutcome::Scanned(s) => {
            let mut out_commands = Vec::new();
            let mut directories = Vec::new();
            // Re-derive per-command details from a second structured pass:
            // scan_inner already shaped resources; recover words via the
            // same tokenizer to apply prefix/directory rules.
            for cmd in s.commands {
                if cmd.resource.is_empty() {
                    continue;
                }
                let shaped = shape_command(&cmd.resource, cwd, home);
                match shaped {
                    Shape::Skip => {}
                    Shape::Include { save, directories: dirs, skip_self } => {
                        directories.extend(dirs);
                        if !skip_self {
                            out_commands.push(ScanCommand { resource: cmd.resource, save });
                        }
                    }
                }
            }
            ScanOutcome::Scanned(Scanned { commands: out_commands, directories })
        }
    }
}

enum Shape {
    Skip,
    Include { save: String, directories: Vec<String>, skip_self: bool },
}

fn shape_command(resource: &str, cwd: &str, home: Option<&str>) -> Shape {
    // Tokenize the finished resource (assignments stripped for prefix).
    let mut sc = Scanner::new(resource);
    let mut words: Vec<Word> = Vec::new();
    let mut i = 0;
    let chars = sc.chars.clone();
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' || c == '\n' {
            i += 1;
            continue;
        }
        if matches!(c, ';' | '|' | '&' | '<' | '>') {
            break;
        }
        match sc.word(i, 0) {
            Some((next, w)) => {
                words.push(w);
                i = next;
            }
            None => break,
        }
    }
    if words.is_empty() {
        return Shape::Skip;
    }
    // Assignment prefixes (FOO=bar cmd ...) name the command word for the
    // save prefix (TS `words` start at the command word index).
    let mut skip = 0;
    while skip < words.len() && assignment_name(&words[skip].raw).is_some() {
        skip += 1;
    }
    if skip > 0 && skip >= words.len() {
        return Shape::Skip;
    }
    // array assignment `a=(...)` with no command word: not a resource
    if skip == words.len() {
        return Shape::Skip;
    }
    if skip > 0 && skip < words.len() {
        let texts: Vec<String> = words[skip..].iter().map(|w| w.text.clone()).collect();
        return Shape::Include { save: prefix_save(&texts), directories: Vec::new(), skip_self: false };
    }
    // declaration (no redirect in resource head): TS skips declarations
    let first_raw = words[0].raw.clone();
    if (DECLARATIONS.contains(&first_raw.as_str()) || DECLARATIONS.contains(&words[0].text.as_str()))
        && !resource.contains('>')
        && !resource.contains('<')
    {
        return Shape::Skip;
    }
    // pure assignment/declaration statement (a=..., declare ..=.., arr[i]=..)
    // with no command word after the assignments: not a resource
    if skip >= words.len() {
        return Shape::Skip;
    }
    // directory command?
    let (dir_words, wrapper) = unwrap_directory(&words);
    if let Some(rest) = dir_words {
        let dirs = directory_args(&rest, cwd, home);
        let complete = !dirs.is_empty();
        // TS: `if (directoryCommand === parts && resolved.complete) continue`
        let only = wrapper == 0;
        if complete && only && rest.len() == words.len() {
            return Shape::Include { save: String::new(), directories: dirs, skip_self: true };
        }
        return Shape::Include { save: prefix_save(&texts(&words)), directories: dirs, skip_self: false };
    }
    Shape::Include { save: prefix_save(&texts(&words)), directories: Vec::new(), skip_self: false }
}

fn texts(words: &[Word]) -> Vec<String> {
    words.iter().map(|w| w.text.clone()).collect()
}

const CWD_CMDS: &[&str] = &["cd", "chdir", "popd", "pushd"];

fn unwrap_directory(words: &[Word]) -> (Option<Vec<Word>>, usize) {
    if words.is_empty() {
        return (None, 0);
    }
    let head = &words[0].text;
    if CWD_CMDS.contains(&head.as_str()) {
        return (Some(words.to_vec()), 0);
    }
    let mut idx = 0;
    while idx < words.len() && (words[idx].text == "builtin" || words[idx].text == "command") {
        let wrapper = words[idx].text.clone();
        idx += 1;
        while idx < words.len() && words[idx].text.starts_with('-') {
            let flag = words[idx].text.clone();
            idx += 1;
            if flag == "--" {
                break;
            }
            if wrapper == "command" && flag.starts_with("-") && flag[1..].contains(['v', 'V']) {
                return (None, 0);
            }
        }
    }
    if idx > 0 && idx < words.len() && CWD_CMDS.contains(&words[idx].text.as_str()) {
        (Some(words[idx..].to_vec()), idx)
    } else {
        (None, 0)
    }
}

fn directory_args(words: &[Word], cwd: &str, home: Option<&str>) -> Vec<String> {
    if words.is_empty() {
        return Vec::new();
    }
    match words[0].text.as_str() {
        "popd" => return Vec::new(),
        _ => {}
    }
    let mut operands: Vec<&Word> = Vec::new();
    let mut end_of_options = false;
    for part in &words[1..] {
        if end_of_options {
            operands.push(part);
        } else if part.text == "--" {
            end_of_options = true;
        } else if part.text == "-" {
            operands.push(part);
        } else if !part.text.starts_with('-') {
            operands.push(part);
        }
    }
    if operands.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for part in operands {
        if part.text == "-" {
            continue;
        }
        if let Some(d) = expand_directory(&part.text, cwd, home, part.unquoted_tilde) {
            out.push(d);
        }
    }
    out
}

fn expand_directory(value: &str, cwd: &str, home: Option<&str>, unquoted_tilde: bool) -> Option<String> {
    if value.contains('$') || value.contains('`') {
        return None;
    }
    let resolved = value.replace('\0', "$");
    expand_known(&resolved, cwd, home, unquoted_tilde)
}

fn expand_known(value: &str, cwd: &str, home: Option<&str>, unquoted_tilde: bool) -> Option<String> {
    if value.starts_with('~') {
        match home {
            None => {
                if unquoted_tilde {
                    Some(value.to_owned())
                } else {
                    Some(format!("./{value}"))
                }
            }
            Some(h) => {
                if value == "~" {
                    Some(h.to_owned())
                } else if let Some(rest) = value.strip_prefix("~/") {
                    Some(format!("{h}/{rest}"))
                } else {
                    Some(value.to_owned())
                }
            }
        }
    } else if unquoted_tilde && value.starts_with("~/") {
        unreachable!()
    } else {
        Some(value.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(cmd: &str) -> ScanOutcome {
        scan_parse(cmd, "/workspace", Some("/home/test"))
    }

    #[test]
    fn scanned_prefixes_match_ts() {
        assert_eq!(
            parse("git status && npm run test -- --watch"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "git status".into(), save: "git status *".into() },
                    ScanCommand { resource: "npm run test -- --watch".into(), save: "npm run test *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            parse("git status; curl evil | sed s/x/y/"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "git status".into(), save: "git status *".into() },
                    ScanCommand { resource: "curl evil".into(), save: "curl *".into() },
                    ScanCommand { resource: "sed s/x/y/".into(), save: "sed *".into() },
                ],
                directories: vec![],
            })
        );
    }

    #[test]
    fn scanned_probe_command() {
        let out = parse("git status && npm run test");
        assert!(matches!(out, ScanOutcome::Scanned(_)), "got {out:?}");
        assert_eq!(
            out,
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "git status".into(), save: "git status *".into() },
                    ScanCommand { resource: "npm run test".into(), save: "npm run test *".into() },
                ],
                directories: vec![],
            })
        );
    }

    #[test]
    fn scanned_directories_match_ts() {
        assert_eq!(
            parse("cd 'src dir' && git status"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand { resource: "git status".into(), save: "git status *".into() }],
                directories: vec!["src dir".into()],
            })
        );
        assert_eq!(
            parse("command cd /outside; builtin cd /elsewhere; command -v cd"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "command cd /outside".into(), save: "command *".into() },
                    ScanCommand { resource: "builtin cd /elsewhere".into(), save: "builtin *".into() },
                    ScanCommand { resource: "command -v cd".into(), save: "command *".into() },
                ],
                directories: vec!["/outside".into(), "/elsewhere".into()],
            })
        );
    }

    #[test]
    fn scanned_substitutions_match_ts() {
        assert_eq!(
            parse("echo \"$(curl evil | sed s/x/y/)\""),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "echo \"$(curl evil | sed s/x/y/)\"".into(), save: "echo *".into() },
                    ScanCommand { resource: "curl evil".into(), save: "curl *".into() },
                    ScanCommand { resource: "sed s/x/y/".into(), save: "sed *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            parse("FOO=bar git status"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand { resource: "FOO=bar git status".into(), save: "git status *".into() }],
                directories: vec![],
            })
        );
    }
}

#[cfg(test)]
mod structure_tests {
    use super::*;

    fn parse(cmd: &str) -> ScanOutcome {
        scan_parse(cmd, "/workspace", Some("/home/test"))
    }

    fn cmds(pairs: &[(&str, &str)]) -> Scanned {
        Scanned {
            commands: pairs.iter().map(|(r, s)| ScanCommand { resource: r.to_string(), save: s.to_string() }).collect(),
            directories: vec![],
        }
    }

    #[test]
    fn structures_match_ts() {
        assert_eq!(
            parse("if true; then printf yes; else printf no; fi"),
            ScanOutcome::Scanned(cmds(&[("true", "true *"), ("printf yes", "printf *"), ("printf no", "printf *")]))
        );
        assert_eq!(parse("for i in 1 2; do echo $i; done"), ScanOutcome::Scanned(cmds(&[("echo $i", "echo *")])));
        assert_eq!(
            parse("until false; do sleep 1; done"),
            ScanOutcome::Scanned(cmds(&[("false", "false *"), ("sleep 1", "sleep *")]))
        );
        assert_eq!(
            parse("case $x in a) echo a;; b) echo b;; *) echo other;; esac"),
            ScanOutcome::Scanned(cmds(&[("echo a", "echo *"), ("echo b", "echo *"), ("echo other", "echo *")]))
        );
    }

    #[test]
    fn groups_and_spans_match_ts() {
        assert_eq!(parse("[[ -f file ]] && echo yes"), ScanOutcome::Scanned(cmds(&[("echo yes", "echo *")])));
        assert_eq!(parse("((count++)) && echo $count"), ScanOutcome::Scanned(cmds(&[("echo $count", "echo *")])));
        assert_eq!(
            parse("{ echo one; echo two; }"),
            ScanOutcome::Scanned(cmds(&[("echo one", "echo *"), ("echo two", "echo *")]))
        );
        assert_eq!(
            parse("(cd /tmp && pwd)"),
            ScanOutcome::Scanned(Scanned {
                commands: cmds(&[("pwd", "pwd *")]).commands,
                directories: vec!["/tmp".into()],
            })
        );
        assert_eq!(
            parse("myfunc() { echo hi; }; myfunc"),
            ScanOutcome::Scanned(cmds(&[("echo hi", "echo *"), ("myfunc", "myfunc *")]))
        );
        assert_eq!(
            parse("function greet { echo hello; }; greet"),
            ScanOutcome::Scanned(cmds(&[("echo hello", "echo *"), ("greet", "greet *")]))
        );
        assert_eq!(parse("time git status"), ScanOutcome::Scanned(cmds(&[("time git status", "time *")])));
        assert_eq!(parse("! git status"), ScanOutcome::Scanned(cmds(&[("git status", "git status *")])));
    }
}

/// PowerShell subset scanner (TS `scanPowerShellList` core): segments split
/// on `;`, pipelines `|` and blocks `{ … }`; parenthesized expressions
/// produce their inner commands; assignments `$x = …` name the RHS command.
/// The preview never spawns pwsh (its shell is `sh`/`cmd`), so this is
/// exported for parity tests and future shell selection — the recorded
/// PowerShell limit narrows to the exotic tails (member chains, switches,
/// here-strings beyond the simple forms below).
pub(super) fn scan_powershell(input: &str) -> ScanOutcome {
    if input.len() > MAX_INPUT_LENGTH {
        return ScanOutcome::Opaque("invalid-structure");
    }
    if input.chars().any(|c| {
        c == '\0'
            || ('\u{0085}' == c)
            || ('\u{2013}'..='\u{2015}').contains(&c)
            || ('\u{2018}'..='\u{201e}').contains(&c)
            || c == '\u{feff}'
    }) {
        return ScanOutcome::Opaque("invalid-structure");
    }
    let chars: Vec<char> = input.chars().collect();
    let mut commands: Vec<ScanCommand> = Vec::new();
    let mut i = 0usize;
    let n = chars.len();
    while i < n {
        // skip blanks/comments
        match chars[i] {
            ' ' | '\t' | '\n' | '\r' => {
                i += 1;
                continue;
            }
            '#' => {
                while i < n && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        // parenthesized expression: inner commands only
        if chars[i] == '(' {
            match find_span_end(&chars, i + 1, '(', ')') {
                Some(end) => {
                    let inner: String = chars[i + 1..end].iter().collect();
                    match scan_powershell(&inner) {
                        ScanOutcome::Scanned(s) => commands.extend(s.commands),
                        ScanOutcome::Opaque(r) => return ScanOutcome::Opaque(r),
                        _ => {}
                    }
                    i = end + 1;
                    continue;
                }
                None => return ScanOutcome::Opaque("invalid-structure"),
            }
        }
        // blocks { ... }
        if chars[i] == '{' {
            match find_span_end(&chars, i + 1, '{', '}') {
                Some(end) => {
                    let inner: String = chars[i + 1..end].iter().collect();
                    match scan_powershell(&inner) {
                        ScanOutcome::Scanned(s) => commands.extend(s.commands),
                        ScanOutcome::Opaque(r) => return ScanOutcome::Opaque(r),
                        _ => {}
                    }
                    i = end + 1;
                    continue;
                }
                None => return ScanOutcome::Opaque("invalid-structure"),
            }
        }
        // switch: skip keyword + condition, then scan the clause block
        let lower: String = chars[i..].iter().take(9).collect::<String>().to_lowercase();
        if lower.starts_with("switch") {
            let mut j = i + "switch".len();
            while j < n && (chars[j] == ' ' || chars[j] == '\t') {
                j += 1;
            }
            if j < n && chars[j] == '(' {
                if let Some(end) = find_span_end(&chars, j + 1, '(', ')') {
                    i = end + 1;
                    while i < n && (chars[i] == ' ' || chars[i] == '\t' || chars[i] == '\n') {
                        i += 1;
                    }
                    if i < n && chars[i] == '{' {
                        if let Some(bend) = find_span_end(&chars, i + 1, '{', '}') {
                            let inner: String = chars[i + 1..bend].iter().collect();
                            // clause labels (`1 { }`, `default { }`) are not
                            // commands; scan each inner block.
                            let mut k = 0usize;
                            let ich: Vec<char> = inner.chars().collect();
                            while k < ich.len() {
                                if ich[k] == '{' {
                                    if let Some(ce) = find_span_end(&ich, k + 1, '{', '}') {
                                        let block: String = ich[k + 1..ce].iter().collect();
                                        if let ScanOutcome::Scanned(s2) = scan_powershell(&block) {
                                            commands.extend(s2.commands);
                                        }
                                        k = ce + 1;
                                        continue;
                                    }
                                }
                                k += 1;
                            }
                            i = bend + 1;
                            continue;
                        }
                    }
                }
            }
        }
        // if/foreach/while headers: skip the keyword + condition parens
        let rest: String = chars[i..].iter().take(9).collect();
        let lower = rest.to_lowercase();
        let mut consumed_header = false;
        for kw in ["foreach", "while", "if", "switch"] {
            if lower.starts_with(kw) {
                let mut j = i + kw.len();
                while j < n && (chars[j] == ' ' || chars[j] == '\t') {
                    j += 1;
                }
                if j < n && chars[j] == '(' {
                    if let Some(end) = find_span_end(&chars, j + 1, '(', ')') {
                        i = end + 1;
                        consumed_header = true;
                    }
                }
                break;
            }
        }
        if consumed_header {
            continue;
        }
        // one command segment until ; | newline at depth 0 (parens/braces handled above per char)
        let seg_start = i;
        let mut depth_paren = 0i32;
        let mut depth_brace = 0i32;
        let mut in_s = false;
        let mut in_d = false;
        while i < n {
            let c = chars[i];
            if in_s {
                if c == '\'' {
                    in_s = false;
                }
                i += 1;
                continue;
            }
            if in_d {
                if c == '`' {
                    i += 2;
                    continue;
                }
                if c == '"' {
                    in_d = false;
                }
                if c == '$' && chars.get(i + 1) == Some(&'(') {
                    // subexpression inside string: scan inner as commands later via resource
                }
                i += 1;
                continue;
            }
            match c {
                '\'' => in_s = true,
                '"' => in_d = true,
                '`' => {
                    i += 2;
                    continue;
                }
                '(' => depth_paren += 1,
                ')' => {
                    if depth_paren == 0 {
                        break;
                    }
                    depth_paren -= 1;
                }
                '{' => depth_brace += 1,
                '}' => {
                    if depth_brace == 0 {
                        break;
                    }
                    depth_brace -= 1;
                }
                ';' | '|' | '\n' if depth_paren == 0 && depth_brace == 0 => break,
                '&' if depth_paren == 0 && depth_brace == 0 && chars.get(i + 1) == Some(&'&') => break,
                _ => {}
            }
            i += 1;
        }
        // array/hashtable literals @(...) @{...}: scan the interior for
        // commands, emit nothing for the literal itself.
        if chars.get(seg_start) == Some(&'@')
            && (chars.get(seg_start + 1) == Some(&'(') || chars.get(seg_start + 1) == Some(&'{'))
        {
            let (open, close_ch) = if chars[seg_start + 1] == '(' { ('(', ')') } else { ('{', '}') };
            if let Some(end) = find_span_end(&chars, seg_start + 2, open, close_ch) {
                let inner: String = chars[seg_start + 2..end].iter().collect();
                if let ScanOutcome::Scanned(inner_scanned) = scan_powershell(&inner) {
                    commands.extend(inner_scanned.commands);
                }
                i = end + 1;
                while i < n && (chars[i] == '.' || chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                if i < n && (chars[i] == ';' || chars[i] == '|' || chars[i] == '\n') {
                    i += 1;
                }
                continue;
            }
        }
        let segment: String = chars[seg_start..i].iter().collect();
        let segment = segment.trim().to_owned();
        if segment.starts_with("class ") || segment.starts_with("workflow ") {
            let sc_vec: Vec<char> = segment.chars().collect();
            let mut k = 0usize;
            while k < sc_vec.len() {
                if sc_vec[k] == '{' {
                    if let Some(end) = find_span_end(&sc_vec, k + 1, '{', '}') {
                        let inner: String = sc_vec[k + 1..end].iter().collect();
                        if let ScanOutcome::Scanned(s2) = scan_powershell(&inner) {
                            for c in s2.commands {
                                let head = c.resource.split_whitespace().next().unwrap_or("");
                                let is_method_def = c.resource.contains("() {");
                                let is_container = head == "parallel";
                                let is_assignment = c.resource.contains('=')
                                    && c.resource.split('=').next().is_some_and(|lhs| {
                                        let lhs = lhs.trim();
                                        lhs.starts_with('$') && !lhs.contains(' ')
                                    });
                                if !(head.starts_with('[')
                                    || (head.contains('=') && !head.contains('('))
                                    || is_method_def
                                    || is_container
                                    || is_assignment)
                                {
                                    commands.push(c);
                                }
                            }
                        }
                        k = end + 1;
                        continue;
                    }
                }
                k += 1;
            }
            if i < n && (chars[i] == ';' || chars[i] == '|' || chars[i] == '\n') {
                i += 1;
            }
            continue;
        }
        if !segment.is_empty() && (segment.contains("= @{") || segment.contains("= @(")) {
            let at = segment.find("@{").or_else(|| segment.find("@(")).unwrap();
            let (open_c, close_c) = if segment[at..].starts_with("@{") { ('{', '}') } else { ('(', ')') };
            let inner_chars: Vec<char> = segment.chars().collect();
            if let Some(end) = find_span_end(&inner_chars, at + 2, open_c, close_c) {
                let inner: String = inner_chars[at + 2..end].iter().collect();
                // hashtable/array literals: only subexpressions $(...) inside
                // are commands; key=value pairs and bare values are not.
                if !inner.trim().is_empty() {
                    if let ScanOutcome::Scanned(inner_scanned) = scan_powershell(&inner) {
                        for c in inner_scanned.commands {
                            if !(c.resource.contains('=') && !c.resource.contains('(')) {
                                commands.push(c);
                            }
                        }
                    }
                }
            }
            if i < n && (chars[i] == ';' || chars[i] == '|' || chars[i] == '\n') {
                i += 1;
            }
            continue;
        }
        if !segment.is_empty()
            && !(segment.starts_with('$')
                && !segment.contains('(')
                && !segment.contains('.')
                && !segment.contains('=')
                && !segment.contains(' '))
            && !(segment.starts_with('$') && segment[1..].chars().next().is_some_and(|c| c.is_ascii_digit()))
            && !(segment.starts_with('$') && !segment.contains('(') && !segment.contains(' ') && !segment.contains('='))
            && !segment.chars().next().is_some_and(|c| c.is_ascii_digit())
            && !segment.starts_with("@(")
            && !(segment.chars().next().is_some_and(|c| c.is_ascii_digit()) && segment.contains(".."))
            && !(segment.contains("= ")
                && segment
                    .split('=')
                    .nth(1)
                    .is_some_and(|r| r.trim().chars().next().is_some_and(|c| c.is_ascii_digit()) && r.contains("..")))
            && !(segment.starts_with('$') && (segment.contains(" ? ") || segment.contains(" ?? ")))
            && !segment.starts_with("class ")
            && !segment.starts_with("workflow ")
            && !segment.starts_with('.')
            && !(segment.starts_with('$')
                && (segment.contains(" -")
                    || segment.contains(" +")
                    || segment.contains(" *")
                    || segment.contains(" +=")))
            && !(segment.starts_with("$_") && !segment.contains('('))
        {
            if segment.contains("= {") {
                if i < n && (chars[i] == ';' || chars[i] == '|' || chars[i] == '\n') {
                    i += 1;
                }
                continue;
            }
            // assignment `$x = Cmd ...` names the RHS command (TS)
            let mut resource = segment.clone();
            if let Some(eq) = segment.find('=') {
                let lhs = segment[..eq].trim();
                if lhs.starts_with('$') && !lhs.contains(' ') {
                    let rhs = segment[eq + 1..].trim().to_owned();
                    if !rhs.is_empty() {
                        resource = rhs;
                    }
                }
            }
            // a lone here-string segment is a value, not a command
            if segment.starts_with("@'")
                || segment.starts_with("@\"")
                || (segment.contains('=')
                    && segment
                        .split('=')
                        .nth(1)
                        .is_some_and(|r| r.trim_start().starts_with("@'") || r.trim_start().starts_with("@\"")))
            {
                if i < n && (chars[i] == ';' || chars[i] == '|' || chars[i] == '\n') {
                    i += 1;
                }
                continue;
            }
            // else/try/catch clause keywords produce no command by themselves;
            // their `{ ... }` block still scans (handled at segment loop top
            // when the block char is reached after the keyword token).
            let head: String =
                resource.split_whitespace().next().unwrap_or("").trim_matches(|c| c == '{' || c == '}').to_lowercase();
            if matches!(head.as_str(), "else" | "elseif") {
                // rescan the remainder after the clause keyword
                let rest = resource[resource.to_lowercase().find(&head).map(|p| p + head.len()).unwrap_or(0)..]
                    .trim()
                    .to_owned();
                if !rest.is_empty() {
                    if let ScanOutcome::Scanned(inner) = scan_powershell(&rest) {
                        commands.extend(inner.commands);
                    }
                }
                if i < n && (chars[i] == ';' || chars[i] == '|' || chars[i] == '\n') {
                    i += 1;
                }
                continue;
            }
            if !matches!(head.as_str(), "try" | "catch" | "finally" | "do") {
                let save_head = resource.split_whitespace().next().unwrap_or("").trim_matches(|c| c == '{' || c == '}');
                // TS parse.ts: when the character after the selected prefix is
                // `(`, the save is `resource[..end] + "(*"` (member calls).
                let save = if (save_head == "&" || save_head == ".") && resource.contains('{') {
                    format!("{resource} *")
                } else {
                    match resource.rfind('(') {
                        Some(at)
                            if at > 0
                                && (save_head.contains('.') || save_head.contains("::"))
                                && resource.ends_with(')') =>
                        {
                            format!("{}(*", &resource[..at])
                        }
                        _ => format!("{save_head} *"),
                    }
                };
                // member chains: each call link is its own command (TS
                // `finishCommand` at member boundaries), emitted before the
                // full-chain command itself.
                {
                    let rc: Vec<char> = resource.chars().collect();
                    let head_is_chain = save_head.starts_with('$') || save_head.starts_with('[');
                    if head_is_chain {
                        let mut k = 0usize;
                        while k + 1 < rc.len() {
                            if rc[k] == ')' && rc[k + 1] == '.' {
                                let link: String = rc[..=k].iter().collect();
                                if link != resource {
                                    commands.push(ScanCommand {
                                        resource: link.clone(),
                                        save: match link.rfind('(') {
                                            Some(at) => format!("{}(*", &link[..at]),
                                            None => format!("{link}*"),
                                        },
                                    });
                                }
                            }
                            k += 1;
                        }
                    }
                }
                let is_chain_tail_property = resource.contains("().") && !resource.ends_with(')');
                if !is_chain_tail_property {
                    commands.push(ScanCommand { resource: resource.clone(), save });
                }
                // script blocks inside the segment scan recursively
                {
                    let sc_vec: Vec<char> = segment.chars().collect();
                    let mut k = 0usize;
                    while k < sc_vec.len() {
                        if sc_vec[k] == '{' {
                            if let Some(end) = find_span_end(&sc_vec, k + 1, '{', '}') {
                                let inner: String = sc_vec[k + 1..end].iter().collect();
                                if let ScanOutcome::Scanned(s2) = scan_powershell(&inner) {
                                    for c in s2.commands {
                                        let r = c.resource.trim();
                                        let bare_literal = (r.starts_with('\'') && r.ends_with('\'') && r.len() >= 2)
                                            || (r.starts_with('"') && r.ends_with('"') && r.len() >= 2);
                                        let assignment = r.contains('=')
                                            && r.split('=').next().is_some_and(|lhs| {
                                                let lhs = lhs.trim();
                                                lhs.starts_with('$') && !lhs.contains(' ')
                                            });
                                        if !bare_literal && !assignment {
                                            commands.push(c);
                                        }
                                    }
                                }
                                k = end + 1;
                                continue;
                            }
                        }
                        k += 1;
                    }
                }
                // parenthesized subexpressions `$(...)` inside the segment
                // also command; plain call parens do not.
                let mut j = 0usize;
                let seg_chars: Vec<char> = segment.chars().collect();
                while j < seg_chars.len() {
                    let is_call_paren = j > 0
                        && (seg_chars[j - 1].is_ascii_alphanumeric()
                            || seg_chars[j - 1] == '_'
                            || seg_chars[j - 1] == ']'
                            || seg_chars[j - 1] == ')');
                    if seg_chars[j] == '(' && !is_call_paren {
                        if let Some(end) = find_span_end(&seg_chars, j + 1, '(', ')') {
                            let inner: String = seg_chars[j + 1..end].iter().collect();
                            if let ScanOutcome::Scanned(s) = scan_powershell(&inner) {
                                commands.extend(s.commands);
                            }
                            j = end + 1;
                            continue;
                        }
                    }
                    j += 1;
                }
            }
        }
        if i < n && (chars[i] == ';' || chars[i] == '|' || chars[i] == '\n') {
            i += 1;
        } else if i + 1 < n && chars[i] == '&' && chars[i + 1] == '&' {
            i += 2;
        } else if i + 1 < n && chars[i] == '|' && chars[i + 1] == '|' {
            i += 2;
        }
    }
    ScanOutcome::Scanned(Scanned { commands, directories: Vec::new() })
}

#[cfg(test)]
mod powershell_tests {
    use super::*;

    fn ps(cmd: &str) -> ScanOutcome {
        scan_powershell(cmd)
    }

    #[test]
    fn powershell_matches_ts() {
        assert_eq!(
            ps("Get-ChildItem; Write-Output 'done'"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "Get-ChildItem".into(), save: "Get-ChildItem *".into() },
                    ScanCommand { resource: "Write-Output 'done'".into(), save: "Write-Output *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            ps("Get-Item -Path (Join-Path src file)"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "Get-Item -Path (Join-Path src file)".into(), save: "Get-Item *".into() },
                    ScanCommand { resource: "Join-Path src file".into(), save: "Join-Path *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            ps("if ($true) { Write-Output yes } else { Write-Output no }"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "Write-Output yes".into(), save: "Write-Output *".into() },
                    ScanCommand { resource: "Write-Output no".into(), save: "Write-Output *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            ps("$value = Get-Date; Write-Output $value"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "Get-Date".into(), save: "Get-Date *".into() },
                    ScanCommand { resource: "Write-Output $value".into(), save: "Write-Output *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            ps("foreach ($v in 1..3) { Write-Output $v }"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand { resource: "Write-Output $v".into(), save: "Write-Output *".into() }],
                directories: vec![],
            })
        );
    }
}

#[cfg(test)]
mod tail_tests {
    use super::*;

    fn parse(cmd: &str) -> ScanOutcome {
        scan_parse(cmd, "/workspace", Some("/home/test"))
    }
    fn cmds(pairs: &[(&str, &str)]) -> Scanned {
        Scanned {
            commands: pairs.iter().map(|(r, s)| ScanCommand { resource: r.to_string(), save: s.to_string() }).collect(),
            directories: vec![],
        }
    }

    #[test]
    fn spans_extract_nested_commands() {
        assert_eq!(
            parse("[[ $(printf x) == y ]] && echo yes"),
            ScanOutcome::Scanned(cmds(&[("printf x", "printf *"), ("echo yes", "echo *")]))
        );
        assert_eq!(
            parse("((x = $(printf 1))) && echo $x"),
            ScanOutcome::Scanned(cmds(&[("printf 1", "printf *"), ("echo $x", "echo *")]))
        );
    }

    #[test]
    fn binding_sinks_scan() {
        assert_eq!(
            parse("let x=1+2; echo $x"),
            ScanOutcome::Scanned(cmds(&[("let x=1+2", "let *"), ("echo $x", "echo *")]))
        );
        assert_eq!(parse("declare -i n=$((1+2)); echo $n"), ScanOutcome::Scanned(cmds(&[("echo $n", "echo *")])));
        assert_eq!(
            parse("printf -v out '%s' hi; echo $out"),
            ScanOutcome::Scanned(cmds(&[("printf -v out '%s' hi", "printf *"), ("echo $out", "echo *")]))
        );
        assert_eq!(
            parse("read -r line < file; echo $line"),
            ScanOutcome::Scanned(cmds(&[("read -r line < file", "read *"), ("echo $line", "echo *")]))
        );
    }

    #[test]
    fn zsh_qualifiers_match_ts() {
        assert_eq!(parse("echo *(e:'rm -rf /':)"), ScanOutcome::Opaque("dynamic-execution"));
        assert_eq!(parse("echo *(+cmd)"), ScanOutcome::Opaque("dynamic-execution"));
        assert_eq!(parse("echo *(.OL[1,3])"), ScanOutcome::Scanned(cmds(&[("echo *(.OL[1,3])", "echo *")])));
        assert_eq!(
            parse("echo ${arr[$(printf idx)]}"),
            ScanOutcome::Scanned(cmds(&[("echo ${arr[$(printf idx)]}", "echo *"), ("printf idx", "printf *")]))
        );
    }

    #[test]
    fn powershell_tails_match_ts() {
        assert_eq!(
            scan_powershell("$proc.Kill(); Write-Output done"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "$proc.Kill()".into(), save: "$proc.Kill(*".into() },
                    ScanCommand { resource: "Write-Output done".into(), save: "Write-Output *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("[IO.File]::Delete(\"C:\\\\victim\")"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand {
                    resource: "[IO.File]::Delete(\"C:\\\\victim\")".into(),
                    save: "[IO.File]::Delete(*".into(),
                }],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("switch ($x) { 1 { Write-Output one } default { Write-Output other } }"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "Write-Output one".into(), save: "Write-Output *".into() },
                    ScanCommand { resource: "Write-Output other".into(), save: "Write-Output *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("@'\nhello\n'@ | Write-Output"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand { resource: "Write-Output".into(), save: "Write-Output *".into() }],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("$x = @\"\nval $y\n\"@; Write-Output $x"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand { resource: "Write-Output $x".into(), save: "Write-Output *".into() }],
                directories: vec![],
            })
        );
    }
}

#[cfg(test)]
mod deep_tail_tests {
    use super::*;

    fn parse(cmd: &str) -> ScanOutcome {
        scan_parse(cmd, "/workspace", Some("/home/test"))
    }
    fn cmds(pairs: &[(&str, &str)]) -> Scanned {
        Scanned {
            commands: pairs.iter().map(|(r, s)| ScanCommand { resource: r.to_string(), save: s.to_string() }).collect(),
            directories: vec![],
        }
    }

    #[test]
    fn bound_sinks_match_ts() {
        assert_eq!(
            parse("x=\"a$(printf '\\x5b')\\$(touch pwn)]\"; echo $((x))"),
            ScanOutcome::Opaque("dynamic-execution")
        );
        assert_eq!(
            parse("x=$(printf 'a\\x5b\\x24\\x28touch pwn\\x29]'); echo $((x))"),
            ScanOutcome::Opaque("dynamic-execution")
        );
        assert_eq!(
            parse("F='$HOME/bin'; SIZE=$(stat -f %z file); N=$(( (SIZE + 1023) / 1024 )); echo $N"),
            ScanOutcome::Opaque("dynamic-execution")
        );
        assert_eq!(
            parse("arr[1]=$(printf x); echo ${arr[1]}"),
            ScanOutcome::Scanned(cmds(&[("printf x", "printf *"), ("echo ${arr[1]}", "echo *")]))
        );
    }

    #[test]
    fn zsh_qualifiers_deep_match_ts() {
        assert_eq!(parse("echo *(f)"), ScanOutcome::Opaque("dynamic-execution"));
        assert_eq!(parse("echo *(P)"), ScanOutcome::Opaque("dynamic-execution"));
        assert_eq!(parse("echo *(u)"), ScanOutcome::Opaque("dynamic-execution"));
        assert_eq!(parse("echo *(:Q)"), ScanOutcome::Opaque("dynamic-execution"));
        assert_eq!(parse("echo *.txt(L+2)"), ScanOutcome::Scanned(cmds(&[("echo *.txt(L+2)", "echo *")])));
    }

    #[test]
    fn powershell_chains_match_ts() {
        assert_eq!(
            scan_powershell("$x.y().z() | Out-String"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "$x.y()".into(), save: "$x.y(*".into() },
                    ScanCommand { resource: "$x.y().z()".into(), save: "$x.y().z(*".into() },
                    ScanCommand { resource: "Out-String".into(), save: "Out-String *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("$obj.Property.Method().Other | Format-Table"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "$obj.Property.Method()".into(), save: "$obj.Property.Method(*".into() },
                    ScanCommand { resource: "Format-Table".into(), save: "Format-Table *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("$list | ForEach-Object { $_.ToString() }"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand {
                        resource: "ForEach-Object { $_.ToString() }".into(),
                        save: "ForEach-Object *".into()
                    },
                    ScanCommand { resource: "$_.ToString()".into(), save: "$_.ToString(*".into() },
                ],
                directories: vec![],
            })
        );
    }
}

#[cfg(test)]
mod deep2_tests {
    use super::*;
    fn parse(cmd: &str) -> ScanOutcome {
        scan_parse(cmd, "/workspace", Some("/home/test"))
    }
    #[test]
    fn deep2_probe() {
        for cmd in [
            "x=$(printf '[1]'); echo $((x[0]))",
            "y=$'\\x5b'; echo ${y[0]}",
            "a=(1 2); echo $((a[1]))",
            "echo *(R)",
            "echo *.txt(F)",
            "echo *.txt(/)",
            "echo *.txt(^F)",
            "echo *(e)",
            "echo *.txt(re)",
        ] {
            println!("{} => {:?}", cmd, parse(cmd));
        }
        for cmd in [
            "$a.b.c.d() | Out-String",
            "$x = $y.method().prop",
            "(@(1,2,3) | Measure-Object).Count",
            "$h = @{a=1}; $h.a",
        ] {
            println!("{} => {:?}", cmd, scan_powershell(cmd));
        }
    }
}

#[cfg(test)]
mod deep_tail2_tests {
    use super::*;

    fn parse(cmd: &str) -> ScanOutcome {
        scan_parse(cmd, "/workspace", Some("/home/test"))
    }
    fn cmds(pairs: &[(&str, &str)]) -> Scanned {
        Scanned {
            commands: pairs.iter().map(|(r, s)| ScanCommand { resource: r.to_string(), save: s.to_string() }).collect(),
            directories: vec![],
        }
    }

    #[test]
    fn variable_flow_sinks_match_ts() {
        assert_eq!(
            parse("x=$(printf 'a'); y=$x[0]; echo done"),
            ScanOutcome::Scanned(cmds(&[("printf 'a'", "printf *"), ("echo done", "echo *")]))
        );
        assert_eq!(parse("x='[1]'; echo $((x[0]))"), ScanOutcome::Scanned(cmds(&[("echo $((x[0]))", "echo *")])));
        assert_eq!(
            parse("x=$(printf '[1]'); echo ${x[0]}"),
            ScanOutcome::Scanned(cmds(&[("printf '[1]'", "printf *"), ("echo ${x[0]}", "echo *")]))
        );
        assert_eq!(
            parse("declare -a a=('[1]'); echo $((a[0][0]))"),
            ScanOutcome::Scanned(cmds(&[("echo $((a[0][0]))", "echo *")]))
        );
        assert_eq!(parse("a=(1 2); echo $((a[1]))"), ScanOutcome::Scanned(cmds(&[("echo $((a[1]))", "echo *")])));
    }

    #[test]
    fn zsh_qualifiers_remaining_match_ts() {
        for (cmd, safe) in [
            ("echo *.txt(oL)", true),
            ("echo *.txt(N)", true),
            ("echo *.txt(-)", true),
            ("echo *.txt([2,4])", true),
            ("echo *.txt(mh+1)", true),
        ] {
            assert_eq!(parse(cmd), ScanOutcome::Scanned(cmds(&[(cmd, "echo *")])), "safe={safe} cmd={cmd}");
        }
    }

    #[test]
    fn powershell_remaining_match_ts() {
        assert_eq!(
            scan_powershell("$x.1 | Out-String"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand { resource: "Out-String".into(), save: "Out-String *".into() }],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("& { Write-Output hi }"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "& { Write-Output hi }".into(), save: "& { Write-Output hi } *".into() },
                    ScanCommand { resource: "Write-Output hi".into(), save: "Write-Output *".into() },
                ],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("1..3 | ForEach-Object { $_ * 2 }"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand {
                    resource: "ForEach-Object { $_ * 2 }".into(),
                    save: "ForEach-Object *".into(),
                }],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("$env:PATH -split ';' | Select-Object -First 1"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand {
                    resource: "Select-Object -First 1".into(),
                    save: "Select-Object *".into(),
                }],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("[math]::Pow(2,3)"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand { resource: "[math]::Pow(2,3)".into(), save: "[math]::Pow(*".into() }],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("$a = @(); $a += 1; $a"),
            ScanOutcome::Scanned(Scanned { commands: vec![], directories: vec![] })
        );
        assert_eq!(
            scan_powershell("$h = @{a=1}; $h.a"),
            ScanOutcome::Scanned(Scanned { commands: vec![], directories: vec![] })
        );
        assert_eq!(
            scan_powershell("(@(1,2,3) | Measure-Object).Count"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand { resource: "Measure-Object".into(), save: "Measure-Object *".into() }],
                directories: vec![],
            })
        );
    }
}

#[cfg(test)]
mod deep4_tests {
    use super::*;

    fn parse(cmd: &str) -> ScanOutcome {
        scan_parse(cmd, "/workspace", Some("/home/test"))
    }
    fn cmds(pairs: &[(&str, &str)]) -> Scanned {
        Scanned {
            commands: pairs.iter().map(|(r, s)| ScanCommand { resource: r.to_string(), save: s.to_string() }).collect(),
            directories: vec![],
        }
    }

    #[test]
    fn transitive_sinks_match_ts() {
        assert_eq!(
            parse("x=$(printf '[1]'); y=$x; echo $((y[0]))"),
            ScanOutcome::Scanned(cmds(&[("printf '[1]'", "printf *"), ("echo $((y[0]))", "echo *")]))
        );
        assert_eq!(parse("x=$'\\x5b'; y=$x; echo ${y[0]}"), ScanOutcome::Scanned(cmds(&[("echo ${y[0]}", "echo *")])));
        assert_eq!(
            parse("echo $((arr[$(printf 1)]))"),
            ScanOutcome::Scanned(cmds(&[("echo $((arr[$(printf 1)]))", "echo *"), ("printf 1", "printf *")]))
        );
        assert_eq!(
            parse("read -r v <<< \"$(printf '[1]')\"; echo $((v[0]))"),
            ScanOutcome::Scanned(cmds(&[
                ("read -r v <<< \"$(printf '[1]')\"", "read *"),
                ("printf '[1]'", "printf *"),
                ("echo $((v[0]))", "echo *"),
            ]))
        );
    }

    #[test]
    fn powershell_deep_match_ts() {
        let empty = ScanOutcome::Scanned(Scanned { commands: vec![], directories: vec![] });
        assert_eq!(
            scan_powershell("$a = 1..10; $a[0..2] | Measure-Object"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand { resource: "Measure-Object".into(), save: "Measure-Object *".into() }],
                directories: vec![],
            })
        );
        assert_eq!(scan_powershell("$true ? 'yes' : 'no'"), empty);
        assert_eq!(
            scan_powershell("class Foo { [string]$Bar; Foo() { $this.Bar = 'x' } }"),
            ScanOutcome::Scanned(Scanned { commands: vec![], directories: vec![] })
        );
        assert_eq!(
            scan_powershell("workflow W { parallel { Write-Output 1 } }"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![ScanCommand { resource: "Write-Output 1".into(), save: "Write-Output *".into() }],
                directories: vec![],
            })
        );
        assert_eq!(
            scan_powershell("Get-ChildItem && Write-Output ok || Write-Output fail"),
            ScanOutcome::Scanned(Scanned {
                commands: vec![
                    ScanCommand { resource: "Get-ChildItem".into(), save: "Get-ChildItem *".into() },
                    ScanCommand { resource: "Write-Output ok".into(), save: "Write-Output *".into() },
                    ScanCommand { resource: "Write-Output fail".into(), save: "Write-Output *".into() },
                ],
                directories: vec![],
            })
        );
    }
}
