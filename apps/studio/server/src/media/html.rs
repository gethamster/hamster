//! HTML media (decision 8ca7f39e, "HTML artifacts as media"): how a page is served so that
//! it runs isolated from Studio.
//!
//! A page is never run in Studio's origin, and never served as the response itself. Studio
//! serves a small shell ([`shell`]) that carries the escaped page HTML on `<body data-page>`
//! and mounts it after `window` `load` into a nested `<iframe sandbox="allow-scripts" srcdoc>`.
//! Deferring the mount with a fresh random `name` prevents browser tab restore
//! (`TabRestoreService`) from replaying a stale `about:srcdoc` child frame entry without its
//! payload. Both carry [`POLICY`] (a `srcdoc` document inherits its parent's policy):
//!
//! - `sandbox allow-scripts` without `allow-same-origin` gives each a fresh, opaque origin
//!   wherever it opens (in Studio's frame or as its own tab), so the page's scripts cannot
//!   read Studio's cookies or storage, call Studio with the viewer's session, or reach
//!   Studio's page. No forms, popups, modals or top-level navigation.
//! - Scripts run: inline, and library scripts, stylesheets and fonts from the three CDNs in
//!   [`CDNS`]. `default-src` and `connect-src` are `'none'`: no other host, and no `fetch`,
//!   XHR, WebSocket or beacon to any host.
//! - The shell's `frame-src 'none'` stops the page from navigating its own frame to another
//!   host (a script, a link or a `<meta>` refresh), which a policy on the page alone cannot.
//!
//! - A page may still move its own frame where a browser does not apply `frame-src` to it:
//!   the shell counts the frame's load events and removes it on the second one, as Studio's
//!   own frame does with the shell.
//!
//! Studio adds [`HEIGHT_SCRIPT`] at the end of the page: it posts the page's height to the
//! shell, which accepts only that one shape from that one frame, sizes the frame, caps it at
//! [`MAX_HEIGHT`] and passes it on to Studio. Nothing else from the frame is trusted.

/// The hosts a page may load library scripts, stylesheets and fonts from.
pub(crate) const CDNS: &str =
    "https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://unpkg.com";

/// The `Content-Security-Policy` of the shell and, inherited, of the page.
pub(crate) const POLICY: &str = concat!(
    "sandbox allow-scripts; default-src 'none'; ",
    "script-src 'unsafe-inline' 'unsafe-eval' https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://unpkg.com; ",
    "style-src 'unsafe-inline' https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://unpkg.com; ",
    "font-src data: https://cdnjs.cloudflare.com https://cdn.jsdelivr.net https://unpkg.com; ",
    "img-src data: blob:; media-src data: blob:; connect-src 'none'; worker-src blob:; ",
    "frame-src 'none'; form-action 'none'; base-uri 'none'; object-src 'none'; frame-ancestors 'self'"
);

/// The tallest a page's frame grows, in CSS pixels.
pub(crate) const MAX_HEIGHT: u32 = 4_000;

/// Studio's script at the end of a page. It posts `{hamsterMediaHeight}` to the shell
/// whenever the page's height changes.
pub(crate) const HEIGHT_SCRIPT: &str = "(()=>{let h=0;const s=()=>{const n=Math.ceil(document.documentElement.getBoundingClientRect().height);if(n!==h){h=n;parent.postMessage({hamsterMediaHeight:n},'*')}};addEventListener('load',s);if(window.ResizeObserver){new ResizeObserver(s).observe(document.documentElement)}s()})()";

/// The shell's script. After `window` `load`, it reads the escaped page HTML from
/// `document.body.dataset.page`, clears the attribute, and mounts a sandboxed `<iframe
/// id="page" sandbox="allow-scripts">` with a fresh random `name` so browser tab restore
/// does not replay a stale `about:srcdoc` child frame entry. It takes a height only from
/// that frame and only in the shape `{hamsterMediaHeight: <number>}`, caps it at
/// [`MAX_HEIGHT`], sizes the frame and passes it on to Studio. On the frame's second load
/// (the page moved it elsewhere), it removes the frame and says so.
const SHELL_SCRIPT: &str = concat!(
    "(()=>{let f=null,h=0,loads=0;const tell=n=>{if(n!==h){h=n;if(parent!==window)parent.postMessage({hamsterMediaHeight:n},'*')}};const mount=()=>{const html=document.body.dataset.page;delete document.body.dataset.page;if(html===undefined)return;f=document.createElement('iframe');f.id='page';f.title=document.title;f.name='p-'+Math.random().toString(36).slice(2);f.setAttribute('sandbox','allow-scripts');f.addEventListener('load',()=>{loads+=1;if(loads<2)return;f.remove();const p=document.createElement('p');p.id='stopped';p.textContent='\\u201c'+f.title+'\\u201d tried to open another address, so ",
    studio_core::product_name!(),
    " stopped it.';document.body.append(p);tell(Math.ceil(document.documentElement.getBoundingClientRect().height))});f.srcdoc=html;document.body.append(f)};addEventListener('load',()=>setTimeout(mount,0));addEventListener('message',e=>{if(!f||!f.isConnected||e.source!==f.contentWindow)return;const d=e.data;if(typeof d!=='object'||d===null||Array.isArray(d))return;const k=Object.keys(d);if(k.length!==1||k[0]!=='hamsterMediaHeight'||typeof d.hamsterMediaHeight!=='number'||!Number.isFinite(d.hamsterMediaHeight))return;const n=Math.max(1,Math.min(4000,Math.ceil(d.hamsterMediaHeight)));f.style.height=n+'px';tell(n)})})()",
);

/// Studio's theme, which a page follows through `data-theme` on its root element. Browsers
/// do not pass the embedder's theme into a cross-origin frame's `prefers-color-scheme`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Theme {
    Light,
    Dark,
}

impl Theme {
    /// A `?theme=` value; anything else is no theme.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// The document Studio serves for an HTML item: a shell holding the page, with
/// [`HEIGHT_SCRIPT`] added at the end of the page (a parser places it in the body). With a
/// theme, a script right after the page's doctype sets `data-theme` and `color-scheme` on
/// its root before it draws.
pub(crate) fn shell(page: &[u8], caption: &str, theme: Option<Theme>) -> Vec<u8> {
    let mut page = String::from_utf8_lossy(page).into_owned();
    if let Some(theme) = theme {
        let name = theme.name();
        let script = format!(
            "<script>document.documentElement.dataset.theme='{name}';document.documentElement.style.colorScheme='{name}'</script>"
        );
        page.insert_str(after_doctype(&page), &script);
    }
    page.push_str("\n<script>");
    page.push_str(HEIGHT_SCRIPT);
    page.push_str("</script>\n");
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
    };
    let escaped = page.replace('&', "&amp;").replace('"', "&quot;");
    let title = escape(caption);
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{title}</title>\
         <style>:root{{color-scheme:light dark}}html,body{{margin:0;padding:0;background:transparent}}\
         iframe{{display:block;border:0;width:100%;height:150px}}\
         p{{margin:0;padding:12px;font:14px system-ui,sans-serif}}</style></head><body data-page=\"{escaped}\">\
         <script>{SHELL_SCRIPT}</script></body></html>"
    )
    .into_bytes()
}

/// Where the page's content starts: after a leading byte-order mark, white space and
/// `<!doctype …>`, so a script put there keeps the page in standards mode.
fn after_doctype(page: &str) -> usize {
    let start = page.len()
        - page
            .trim_start_matches(['\u{feff}', ' ', '\t', '\n', '\r', '\u{c}'])
            .len();
    let rest = &page[start..];
    if rest.len() >= 9 && rest[..9].eq_ignore_ascii_case("<!doctype") {
        return rest.find('>').map_or(start, |end| start + end + 1);
    }
    start
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directive(name: &str) -> Vec<&'static str> {
        POLICY
            .split(';')
            .map(str::trim)
            .find_map(|part| part.strip_prefix(name)?.strip_prefix(' '))
            .unwrap_or_else(|| panic!("{name} missing from {POLICY}"))
            .split_whitespace()
            .collect()
    }

    #[test]
    fn the_page_runs_scripts_in_an_opaque_origin_with_nothing_else_allowed() {
        let sandbox = POLICY.split(';').next().unwrap().trim();
        assert_eq!(sandbox, "sandbox allow-scripts");
        assert_eq!(POLICY.matches("allow-").count(), 1, "{POLICY}");
        for none in [
            "default-src",
            "connect-src",
            "frame-src",
            "form-action",
            "base-uri",
            "object-src",
        ] {
            assert_eq!(directive(none), ["'none'"], "{none}");
        }
        assert_eq!(directive("frame-ancestors"), ["'self'"]);
    }

    #[test]
    fn only_the_three_cdns_serve_libraries() {
        let cdns: Vec<&str> = CDNS.split_whitespace().collect();
        assert_eq!(cdns.len(), 3);
        assert_eq!(
            directive("script-src"),
            [&["'unsafe-inline'", "'unsafe-eval'"][..], &cdns].concat()
        );
        assert_eq!(
            directive("style-src"),
            [&["'unsafe-inline'"][..], &cdns].concat()
        );
        assert_eq!(directive("font-src"), [&["data:"][..], &cdns].concat());
        assert_eq!(directive("img-src"), ["data:", "blob:"]);
        assert!(!POLICY.contains('*'), "{POLICY}");
        assert!(!POLICY.contains("http:"), "{POLICY}");
        assert_eq!(POLICY.matches("https://").count(), 9);
    }

    #[test]
    fn the_shell_holds_the_page_escaped_in_a_sandboxed_frame() {
        let page = b"<!doctype html><p title=\"a&b\">Hi</p><script>parent.x=1</script>";
        let shell = String::from_utf8(shell(page, "Timings <before & after>", None)).unwrap();
        assert!(shell.starts_with("<!doctype html>"));
        // The iframe is mounted dynamically after load so tab restore never replays a stale srcdoc entry.
        assert_eq!(shell.matches("<iframe").count(), 0);
        assert!(shell.contains("<body data-page=\""));
        // The page's quotes and ampersands cannot end the attribute.
        assert!(shell.contains("<p title=&quot;a&amp;b&quot;>Hi</p>"));
        assert!(!shell.contains("title=\"a&b\""));
        // The caption names the document (and the mounted frame via document.title), escaped; nothing names the kind.
        assert!(shell.contains("<title>Timings &lt;before &amp; after></title>"));
        assert!(!shell.to_ascii_lowercase().contains("html page"));
        let page_attr = shell.split("data-page=\"").nth(1).unwrap();
        let page_attr = &page_attr[..page_attr.find('"').unwrap()];
        assert!(page_attr.ends_with(&format!("<script>{HEIGHT_SCRIPT}</script>\n")));
        assert!(shell.contains(SHELL_SCRIPT));
        assert!(SHELL_SCRIPT.contains("setAttribute('sandbox','allow-scripts')"));
        assert!(SHELL_SCRIPT.contains("addEventListener('load',()=>setTimeout(mount,0))"));
        assert!(SHELL_SCRIPT.contains("delete document.body.dataset.page"));
        assert!(SHELL_SCRIPT.contains(&MAX_HEIGHT.to_string()));
        assert!(SHELL_SCRIPT.contains("e.source!==f.contentWindow"));
        assert!(SHELL_SCRIPT.contains("loads<2"));
    }

    #[test]
    fn a_theme_is_set_right_after_the_doctype() {
        let dark = String::from_utf8(shell(b"\n<!DOCTYPE html><p>Hi</p>", "c", Some(Theme::Dark)))
            .unwrap();
        assert!(dark.contains(
            "data-page=\"\n<!DOCTYPE html><script>document.documentElement.dataset.theme='dark';"
        ));
        let bare =
            String::from_utf8(shell(b"<html><p>Hi</p></html>", "c", Some(Theme::Light))).unwrap();
        assert!(
            bare.contains("data-page=\"<script>document.documentElement.dataset.theme='light';")
        );
        assert_eq!(Theme::parse("dark"), Some(Theme::Dark));
        assert_eq!(Theme::parse("light"), Some(Theme::Light));
        assert_eq!(Theme::parse("x';alert(1)"), None);
    }

    /// The caption the browser test's shells carry.
    const CAPTION: &str = "Callback timings";

    /// The web browser test (`web/tests/html-media.browser.mjs`) runs these exact shells and
    /// this policy. `UPDATE_HTML_MEDIA_FIXTURES=1` writes them again after a change here.
    #[test]
    fn the_browser_test_runs_the_shell_and_policy_studio_serves() {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../web/tests/fixtures/html-media");
        let update = std::env::var_os("UPDATE_HTML_MEDIA_FIXTURES").is_some();
        let mut expected = vec![(
            fixtures.join("policy.txt"),
            format!("{POLICY}\n").into_bytes(),
        )];
        for page in ["hostile", "chart", "reload"] {
            let source = std::fs::read(fixtures.join(format!("{page}.html"))).unwrap();
            assert_eq!(
                super::super::kind::sniff(&source).unwrap(),
                super::super::MediaType::Html
            );
            expected.push((
                fixtures.join(format!("{page}.shell.html")),
                shell(&source, CAPTION, None),
            ));
            expected.push((
                fixtures.join(format!("{page}.dark.shell.html")),
                shell(&source, CAPTION, Some(Theme::Dark)),
            ));
        }
        for (path, bytes) in expected {
            if update {
                std::fs::write(&path, &bytes).unwrap();
            }
            assert_eq!(
                std::fs::read(&path).ok().as_deref(),
                Some(bytes.as_slice()),
                "{} is out of date: run with UPDATE_HTML_MEDIA_FIXTURES=1",
                path.display()
            );
        }
    }
}
