//! スレッドHTML→Post変換。Python版 parse.py に対応。
//!
//! Python版は selectolax(CSSセレクタでDOMを辿れるHTMLパーサ)を使っていた。
//! Rustでは同じ立ち位置の scraper クレート(内部はブラウザ級のパーサ html5ever)を使う。
//!
//! 正規表現まわりで1つ、Pythonとの大きな違いに当たった:
//! RustのregexクレートはPythonのreと違って「後読み(lookbehind, (?<!...))」を
//! サポートしていない。これは意図的な設計で、regexクレートは「入力長に対して
//! 必ず線形時間で終わる」ことを保証するため、バックトラックを伴う高度な構文を
//! 最初から採用していない。今回はアンチリンク復元(H_RESTORE_PATTERN)がこれに
//! 該当したので、マッチ位置の1文字前を自分でチェックする形に書き換えた。

use once_cell::sync::Lazy;
use regex::Regex;
use scraper::{ElementRef, Html, Selector};

use crate::models::Post;

/// 他モジュール(export.rs)からも参照される汎用のタグ除去パターン。
pub static HTML_TAG_PATTERN: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]+>").unwrap());

/// 5chの「アンチリンク」表記(先頭hを1文字落とした ttp(s)://)を検出するパターン。
/// 後読みが使えないので、ここでは「hを含まない」判定は呼び出し側で別途行う。
static H_RESTORE_PATTERN: Lazy<Regex> = Lazy::new(|| Regex::new(r"ttps?://").unwrap());

/// レス1件分を表すdiv要素(class属性に'clear post'を含む)を列挙する。
pub fn post_nodes(document: &Html) -> Vec<ElementRef<'_>> {
    let selector = Selector::parse("div").unwrap();
    document
        .select(&selector)
        .filter(|node| {
            node.value()
                .attr("class")
                .map(|cls| cls.contains("clear post"))
                .unwrap_or(false)
        })
        .collect()
}

/// scraperのElementRefから、子要素を含む生のinner HTMLを取り出す。
/// Python版と同じく「開始タグの'>'から終了タグの'<'まで」を文字列操作で切り出す方式。
pub fn inner_html(node: Option<ElementRef>) -> String {
    let Some(node) = node else {
        return String::new();
    };
    let outer = node.html();
    let start = outer.find('>');
    let end = outer.rfind('<');
    match (start, end) {
        (Some(s), Some(e)) if e > s => outer[s + 1..e].to_string(),
        _ => String::new(),
    }
}

/// Python版の (?<!h)(ttps?://) 相当。マッチ直前の1文字を手動で見て、'h'でなければ補う。
pub fn restore_h_prefix(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut last_end = 0;

    for m in H_RESTORE_PATTERN.find_iter(text) {
        result.push_str(&text[last_end..m.start()]);
        let preceded_by_h = text[..m.start()].chars().next_back() == Some('h');
        if !preceded_by_h {
            result.push('h');
        }
        result.push_str(m.as_str());
        last_end = m.end();
    }
    result.push_str(&text[last_end..]);
    result
}

/// 本文HTML断片を、Python版と同じ手順でプレーンテキストに整形する。
fn clean_content(content_html: &str) -> String {
    let text = content_html.replace("<br>", "\n");
    let text = HTML_TAG_PATTERN.replace_all(&text, " ");
    let text = html_escape::decode_html_entities(&text).to_string();
    let text = text.trim();
    restore_h_prefix(text)
}

/// scraperの.text()イテレータで取れる断片を連結し、前後の空白を落とす。
/// Python版の node.text(strip=True) に対応するヘルパー。
fn node_text(node: ElementRef) -> String {
    node.text().collect::<String>().trim().to_string()
}

static UID_TOKEN_PATTERN: Lazy<Regex> = Lazy::new(|| Regex::new(r"ID:\S+").unwrap());

/// レス番号を取り出す。Python版 parse.py の post_num に対応。
///
/// 現行のread.cgiでは番号は <button class="postid"> に移り、span.postid は
/// 存在しない。旧形式(span.postid)とも両対応するため要素種別を固定せず、
/// それも無い場合はレス要素自身の id / data-id 属性を使う。
pub fn post_num(node: ElementRef) -> Option<u32> {
    let postid_sel = Selector::parse(".postid").unwrap();
    if let Some(id_node) = node.select(&postid_sel).next() {
        if let Ok(num) = node_text(id_node).parse::<u32>() {
            return Some(num);
        }
    }
    for attr in ["data-id", "id"] {
        if let Some(raw) = node.value().attr(attr) {
            if !raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(num) = raw.parse::<u32>() {
                    return Some(num);
                }
            }
        }
    }
    None
}

/// 投稿日時文字列を取り出す(現行: <time class="date">、旧: span.date)。
/// Python版 parse.py の post_date_text に対応。
pub fn post_date_text(node: ElementRef) -> String {
    let date_sel = Selector::parse(".date").unwrap();
    node.select(&date_sel)
        .next()
        .map(node_text)
        .unwrap_or_default()
}

/// "ID:xxxx" 形式の投稿者IDを取り出す。Python版 parse.py の post_uid_text に対応。
///
/// 現行ではレス要素の data-userid 属性が最も確実。無い場合は .uid 要素
/// (現行は button.uid で末尾に " [n]" の投稿数カウンタが付く)から
/// IDトークンだけを抜く。旧形式の span.uid にもそのまま効く。
pub fn post_uid_text(node: ElementRef) -> String {
    if let Some(attr) = node.value().attr("data-userid") {
        if !attr.trim().is_empty() {
            return attr.trim().to_string();
        }
    }
    let uid_sel = Selector::parse(".uid").unwrap();
    if let Some(uid_node) = node.select(&uid_sel).next() {
        let text = node_text(uid_node);
        if let Some(m) = UID_TOKEN_PATTERN.find(&text) {
            return m.as_str().to_string();
        }
    }
    String::new()
}

/// スレッドHTMLから軽量なPost一覧(TUI/search/read等の用途向け)を抽出する。
pub fn parse_posts(html_content: &str) -> Vec<Post> {
    let document = Html::parse_document(html_content);

    let username_sel = Selector::parse("span.postusername").unwrap();
    let content_sel = Selector::parse("div.post-content").unwrap();

    let mut posts = Vec::new();

    for node in post_nodes(&document) {
        let Some(num) = post_num(node) else {
            continue;
        };

        let mut name = "名無し".to_string();
        if let Some(name_node) = node.select(&username_sel).next() {
            let cleaned = HTML_TAG_PATTERN
                .replace_all(&inner_html(Some(name_node)), "")
                .trim()
                .to_string();
            if !cleaned.is_empty() {
                name = cleaned;
            }
        }

        let date_part = post_date_text(node);
        let uid_part = post_uid_text(node);
        let date = format!("{date_part} {uid_part}");

        let content_node = node.select(&content_sel).next();
        let message = clean_content(&inner_html(content_node));

        posts.push(Post {
            num,
            name,
            date,
            message,
        });
    }

    posts
}

#[cfg(test)]
mod tests {
    use super::*;

    // 現行read.cgi形式(2026-11実測): 番号はbutton.postid、日時はtime.date、
    // IDはbutton.uidとdivのdata-userid属性。span.postid/span.date/span.uidは無い。
    const CURRENT_FORMAT_HTML: &str = r##"
    <div id="1" data-date="NG" data-userid="ID:WlZUfTFu0" data-id="1" class="clear post">
      <div class="post-header"><div>
        <button type="button" class="postid">1</button>
        <span class="postusername"><b>名無しさん</b></span>
      </div><span class="post-meta"><time class="date" datetime="2026-11-18T15:37:04.44+09:00">2026/11/18(水) 15:37:04.44</time><button type="button" class="uid" disabled="">ID:WlZUfTFu0<span class="uid-count"> [1]</span></button></span></div>
      <div class="post-content">初めての投稿<br>ttp://example.com/</div>
    </div>
    <div id="2" data-date="NG" data-userid="ID:yO2InDoo0" data-id="2" class="clear post">
      <div class="post-header"><div>
        <button type="button" class="postid">2</button>
        <span class="postusername">名無しさん</span>
      </div><span class="post-meta"><time class="date" datetime="2026-11-18T16:12:47.84+09:00">2026/11/18(水) 16:12:47.84</time><button type="button" class="uid" disabled="">ID:yO2InDoo0<span class="uid-count"> [1]</span></button></span></div>
      <div class="post-content">&gt;&gt;1 乙</div>
    </div>
    "##;

    // 旧形式: span.postid / span.date / span.uid(過去のテストとデモが前提していた形)。
    const LEGACY_FORMAT_HTML: &str = r##"
    <div class="clear post">
      <span class="postid">1</span>
      <span class="postusername"><b>名無しさん</b></span>
      <span class="date">2026/09/14(月) 10:00:00</span>
      <span class="uid">ID:abc123</span>
      <div class="post-content">初めての投稿</div>
    </div>
    "##;

    #[test]
    fn parse_posts_reads_current_format() {
        let posts = parse_posts(CURRENT_FORMAT_HTML);
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].num, 1);
        assert_eq!(posts[0].date, "2026/11/18(水) 15:37:04.44 ID:WlZUfTFu0");
        assert!(posts[0].message.contains("初めての投稿"));
        assert_eq!(posts[1].num, 2);
        assert!(posts[1].date.contains("ID:yO2InDoo0"));
    }

    #[test]
    fn parse_posts_reads_legacy_format() {
        let posts = parse_posts(LEGACY_FORMAT_HTML);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].num, 1);
        assert_eq!(posts[0].date, "2026/09/14(月) 10:00:00 ID:abc123");
    }
}
