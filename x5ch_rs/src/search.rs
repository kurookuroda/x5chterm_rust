//! 全板横断検索。Python版 search.py に対応。
//!
//! 検索バックエンドは2つある。
//! - find: 公式 find.5ch.io のスレタイ検索。拾う範囲が広いが並びは勢い順で緩い。
//! - ff5ch: ff5ch.syoboi.jp のスレタイ検索。題名一致の精度は高いが件数は少ない。
//! 既定の Auto は find を主、ff5ch を副とし、find がエラーになるか
//! 0件だった場合に ff5ch へ自動で切り替える。

use once_cell::sync::Lazy;
use regex::Regex;

use crate::errors::SearchError;
use crate::fetch::Fetcher;
use crate::models::ThreadInfo;
use crate::parse::HTML_TAG_PATTERN;
use crate::threads::HistoryStore;

pub const SEARCH_BASE_URL: &str = "https://ff5ch.syoboi.jp/?q=";
pub const FIND_SEARCH_BASE_URL: &str = "https://find.5ch.io/search?q=";

static SEARCH_RESULT_PATTERN: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?i)<a\s+[^>]*href="(https?://[^.]+\.5ch\.(?:net|io)/test/read\.cgi/[^/]+/\d+/?)"[^>]*>(.+?)</a>"#,
    )
    .unwrap()
});
// find.5ch.io の結果は <a class="list_line_link" href="//host/test/read.cgi/...">
// の中に <div class="list_line_link_title">題名 (件数)</div> が入る形。
static FIND_RESULT_PATTERN: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?is)<a\s+class="list_line_link"\s+href="(//[^.]+\.5ch\.(?:net|io)/test/read\.cgi/[^/]+/\d+/?)"[^>]*>\s*<div class="list_line_link_title">(.*?)</div>"#,
    )
    .unwrap()
});
static THREAD_URL_PATTERN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:https?:)?//([^.]+)\.5ch\.(?:net|io)/test/read\.cgi/([^/]+)/(\d+)/?").unwrap());
static TITLE_COUNT_PATTERN: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(.*)\((\d+)\)$").unwrap());
// find は題名の末尾に [数字] の注記を付けることがある (例: "...購入www [862423712] (508)")。
static FIND_TITLE_NOTE_PATTERN: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s*\[\d+\]$").unwrap());

/// 検索バックエンドの選択。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchBackend {
    /// find を主に、失敗・0件なら ff5ch へ切替。
    Auto,
    Find,
    Ff5ch,
}

impl SearchBackend {
    pub fn parse(s: &str) -> Result<Self, SearchError> {
        match s {
            "auto" => Ok(Self::Auto),
            "find" => Ok(Self::Find),
            "ff5ch" => Ok(Self::Ff5ch),
            _ => Err(SearchError(format!("未知の検索バックエンド: {s}"))),
        }
    }
}

/// ff5chはUTF-8で応答するため、妥当性チェックのみ行う(不正バイトは置換文字に)。
pub fn to_valid_utf8(body: &[u8]) -> String {
    String::from_utf8_lossy(body).into_owned()
}

/// Pythonの urllib.parse.quote_plus 相当。スペースは'+'にエンコードする
/// application/x-www-form-urlencoded 形式を、既に依存に入っている url クレートの
/// form_urlencoded モジュールでそのまま再現できる。
pub fn quote_plus(keyword: &str) -> String {
    url::form_urlencoded::byte_serialize(keyword.as_bytes()).collect()
}

/// 1件の検索結果。I/O(fetch)と切り離した純粋データ。
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub dat_file: String,
    pub title: String,
    pub count: u32,
    pub board_url: String,
    pub url: String,
}

fn clean_title(raw_title: &str, unescape: bool, strip_note: bool) -> (String, u32) {
    let mut title = HTML_TAG_PATTERN.replace_all(raw_title, "").trim().to_string();
    if unescape {
        title = html_escape::decode_html_entities(&title).trim().to_string();
    }
    let mut count = 0u32;
    if let Some(cm) = TITLE_COUNT_PATTERN.captures(&title.clone()) {
        title = cm[1].trim().to_string();
        count = cm[2].parse().unwrap_or(0);
    }
    if strip_note {
        title = FIND_TITLE_NOTE_PATTERN.replace(&title, "").trim().to_string();
    }
    (title, count)
}

fn collect_hits(
    caps_iter: impl Iterator<Item = (String, String)>,
    unescape: bool,
    strip_note: bool,
) -> Vec<SearchHit> {
    let mut results = Vec::new();
    for (full_url, raw_title) in caps_iter {
        let Some(url_parts) = THREAD_URL_PATTERN.captures(&full_url) else {
            continue;
        };
        let server = &url_parts[1];
        let board_name = &url_parts[2];
        let dat_num = &url_parts[3];
        let (title, count) = clean_title(&raw_title, unescape, strip_note);
        results.push(SearchHit {
            dat_file: format!("{dat_num}.dat"),
            title,
            count,
            board_url: format!("https://{server}.5ch.io/{board_name}/"),
            url: format!("https://{server}.5ch.io/test/read.cgi/{board_name}/{dat_num}/"),
        });
    }
    results
}

/// ff5ch の検索結果HTMLをSearchHit一覧に変換する(純粋関数)。
pub fn parse_search_results(html_content: &str) -> Vec<SearchHit> {
    collect_hits(
        SEARCH_RESULT_PATTERN
            .captures_iter(html_content)
            .map(|c| (c[1].to_string(), c[2].to_string())),
        false,
        false,
    )
}

/// find.5ch.io の検索結果HTMLをSearchHit一覧に変換する(純粋関数)。
pub fn parse_find_results(html_content: &str) -> Vec<SearchHit> {
    collect_hits(
        FIND_RESULT_PATTERN
            .captures_iter(html_content)
            .map(|c| (c[1].to_string(), c[2].to_string())),
        true,
        true,
    )
}

/// 検索結果を並べ替える。
/// - "asis": バックエンドが返した順のまま (find なら勢い順)。
/// - "new": スレ立て時刻の新しい順。dat番号 (UNIX時刻) の降順で代用する。
/// - "count": レス数の多い順。
pub fn sort_results(mut results: Vec<ThreadInfo>, mode: &str) -> Result<Vec<ThreadInfo>, SearchError> {
    match mode {
        "asis" => Ok(results),
        "new" => {
            results.sort_by_key(|r| {
                std::cmp::Reverse(
                    r.dat_file.trim_end_matches(".dat").parse::<i64>().unwrap_or(0),
                )
            });
            Ok(results)
        }
        "count" => {
            results.sort_by_key(|r| std::cmp::Reverse(r.count));
            Ok(results)
        }
        _ => Err(SearchError(format!("未知のソート方式: {mode}"))),
    }
}

async fn search_with<H: HistoryStore>(
    fetcher: &Fetcher,
    history: &H,
    keyword: &str,
    backend: SearchBackend,
) -> Result<Vec<ThreadInfo>, SearchError> {
    let (search_url, is_find) = match backend {
        SearchBackend::Find => (format!("{FIND_SEARCH_BASE_URL}{}", quote_plus(keyword)), true),
        _ => (format!("{SEARCH_BASE_URL}{}", quote_plus(keyword)), false),
    };

    let (body, _) = fetcher
        .fetch(&search_url)
        .await
        .map_err(|e| SearchError(format!("検索エラー: {e}")))?;

    let html_content = to_valid_utf8(&body);
    let hits = if is_find {
        parse_find_results(&html_content)
    } else {
        parse_search_results(&html_content)
    };

    let mut results = Vec::new();
    for hit in hits {
        let last_read = history.get_last_read(&hit.board_url, &hit.dat_file).await;
        results.push(ThreadInfo {
            dat_file: hit.dat_file,
            title: hit.title,
            count: hit.count,
            ikioi: 0.0,
            board_url: hit.board_url,
            last_read,
            url: hit.url,
        });
    }
    Ok(results)
}

/// キーワードで全板横断検索を行う。
/// Auto (既定相当) は find を主にし、エラー・0件なら ff5ch へ切り替える。
pub async fn search_global<H: HistoryStore>(
    fetcher: &Fetcher,
    history: &H,
    keyword: &str,
    backend: SearchBackend,
) -> Result<Vec<ThreadInfo>, SearchError> {
    match backend {
        SearchBackend::Auto => {
            if let Ok(results) = search_with(fetcher, history, keyword, SearchBackend::Find).await {
                if !results.is_empty() {
                    return Ok(results);
                }
            }
            search_with(fetcher, history, keyword, SearchBackend::Ff5ch).await
        }
        other => search_with(fetcher, history, keyword, other).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_plus_encodes_spaces_as_plus() {
        assert_eq!(quote_plus("Rust 移植"), "Rust+%E7%A7%BB%E6%A4%8D");
    }

    #[test]
    fn parse_search_results_extracts_title_and_count() {
        let sample = r#"<a href="https://egg.5ch.net/test/read.cgi/livejupiter/1700000000/">なんJ移植スレ(123)</a>"#;
        let hits = parse_search_results(sample);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "なんJ移植スレ");
        assert_eq!(hits[0].count, 123);
        assert_eq!(hits[0].dat_file, "1700000000.dat");
        assert_eq!(hits[0].board_url, "https://egg.5ch.io/livejupiter/");
    }

    #[test]
    fn parse_find_results_handles_scheme_relative_and_note() {
        // 2026-11-29 の find.5ch.io 実応答の形 (スキーム相対URL・[数字]注記・エンティティ)。
        let sample = concat!(
            r#"<div class="list_line">"#,
            r#"<a class="list_line_link" href="//greta.5ch.io/test/read.cgi/poverty/1795860860">"#,
            r#"<div class="list_line_link_title">【悲報】楽天ユーザー、金属バットを購入www  [862423712] (508)</div></a></div>"#,
            r#"<div class="list_line">"#,
            r#"<a class="list_line_link" href="//egg.5ch.io/test/read.cgi/stock/1795829409">"#,
            r#"<div class="list_line_link_title">楽天証券 part224  (285)</div></a></div>"#,
        );
        let hits = parse_find_results(sample);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "【悲報】楽天ユーザー、金属バットを購入www");
        assert_eq!(hits[0].count, 508);
        assert_eq!(hits[0].dat_file, "1795860860.dat");
        assert_eq!(hits[0].board_url, "https://greta.5ch.io/poverty/");
        assert_eq!(hits[1].title, "楽天証券 part224");
        assert_eq!(hits[1].count, 285);
    }

    #[test]
    fn backend_parse_and_sort_results() {
        assert_eq!(SearchBackend::parse("auto").unwrap(), SearchBackend::Auto);
        assert_eq!(SearchBackend::parse("find").unwrap(), SearchBackend::Find);
        assert!(SearchBackend::parse("bogus").is_err());

        let mk = |dat: &str, count: u32| ThreadInfo {
            dat_file: format!("{dat}.dat"),
            title: "t".into(),
            count,
            ikioi: 0.0,
            board_url: "https://medaka.5ch.io/market/".into(),
            last_read: 0,
            url: format!("https://medaka.5ch.io/test/read.cgi/market/{dat}/"),
        };
        let rs = vec![mk("1700000000", 5), mk("1790000000", 1), mk("1750000000", 9)];
        let by_new = sort_results(rs.clone(), "new").unwrap();
        assert_eq!(by_new[0].dat_file, "1790000000.dat");
        let by_count = sort_results(rs.clone(), "count").unwrap();
        assert_eq!(by_count[0].count, 9);
        assert!(sort_results(rs, "bogus").is_err());
    }
}
