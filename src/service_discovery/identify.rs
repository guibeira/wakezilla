//! Conservative product identification from a bounded HTTP response.

use once_cell::sync::Lazy;
use scraper::{Html, Selector};

static TITLE: Lazy<Selector> =
    Lazy::new(|| Selector::parse("title").unwrap_or_else(|_| unreachable!("constant selector")));
static SCRIPTS: Lazy<Selector> =
    Lazy::new(|| Selector::parse("script").unwrap_or_else(|_| unreachable!("constant selector")));
static ICONS: Lazy<Selector> = Lazy::new(|| {
    Selector::parse("link[rel][href]").unwrap_or_else(|_| unreachable!("constant selector"))
});
static BASE: Lazy<Selector> = Lazy::new(|| {
    Selector::parse("base[href]").unwrap_or_else(|_| unreachable!("constant selector"))
});
static DESCRIPTION: Lazy<Selector> = Lazy::new(|| {
    Selector::parse("meta[name][content]").unwrap_or_else(|_| unreachable!("constant selector"))
});

pub(crate) struct Identification {
    pub name: Option<String>,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub evidence: Vec<String>,
    pub icons: Vec<String>,
    pub base: Option<String>,
}

impl Identification {
    /// Keep page/product identity ahead of a port-based suggestion.
    pub(crate) fn suggest_known_port(&mut self, port: u16) {
        if self.name.is_none() {
            if let Some(service) = wakezilla_common::known_service(port) {
                self.name = Some(service.name.into());
                self.evidence.push(format!(
                    "Name suggested from port {port}. Confirm or edit it before saving."
                ));
            }
        }
    }
}

pub(crate) fn identify(body: &[u8], server: Option<&str>, plex_header: bool) -> Identification {
    let body = String::from_utf8_lossy(body);
    let document = Html::parse_document(&body);
    let title = document
        .select(&TITLE)
        .next()
        .map(|t| {
            t.text()
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(160)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty());
    let mut primary_icons = Vec::new();
    let mut touch_icons = Vec::new();
    for (priority, href) in document.select(&ICONS).filter_map(|link| {
        let rel = link.value().attr("rel")?;
        let primary = rel
            .split_ascii_whitespace()
            .any(|r| r.eq_ignore_ascii_case("icon"));
        let touch = rel
            .split_ascii_whitespace()
            .any(|r| r.eq_ignore_ascii_case("apple-touch-icon"));
        (primary || touch).then(|| {
            (
                if primary { 0 } else { 1 },
                link.value().attr("href").unwrap_or_default().to_owned(),
            )
        })
    }) {
        let icons = if priority == 0 {
            &mut primary_icons
        } else {
            &mut touch_icons
        };
        if icons.len() < 8 {
            icons.push(href);
        }
    }
    let description = document.select(&DESCRIPTION).find_map(|element| {
        if !element
            .value()
            .attr("name")?
            .eq_ignore_ascii_case("description")
        {
            return None;
        }
        let value = element
            .value()
            .attr("content")?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        (!value.is_empty()).then(|| {
            value
                .chars()
                .take(wakezilla_common::MAX_SERVICE_DESCRIPTION_CHARS)
                .collect()
        })
    });
    let icons = primary_icons
        .into_iter()
        .chain(touch_icons)
        .take(8)
        .collect();
    let base = document
        .select(&BASE)
        .next()
        .and_then(|e| e.value().attr("href"))
        .map(str::to_owned);
    let lower = body.to_ascii_lowercase();
    let lower_title = title.as_deref().unwrap_or_default().to_ascii_lowercase();
    let title_is =
        |product: &str| lower_title == product || lower_title.starts_with(&format!("{product} -"));
    let grafana_script = document.select(&SCRIPTS).any(|script| {
        script
            .text()
            .any(|text| text.to_ascii_lowercase().contains("window.grafanabootdata"))
    });
    let product = if title_is("jellyfin")
        || lower.contains("name=\"application-name\" content=\"jellyfin\"")
    {
        Some((
            "Jellyfin",
            "jellyfin",
            "Jellyfin page title or application identity",
        ))
    } else if title_is("grafana") || grafana_script {
        Some(("Grafana", "grafana", "Grafana page title or bootstrap data"))
    } else if title_is("portainer") || lower.contains("ng-app=\"portainer\"") {
        Some((
            "Portainer",
            "portainer",
            "Portainer page title or application identity",
        ))
    } else if title_is("home assistant") || lower.contains("<home-assistant") {
        Some((
            "Home Assistant",
            "home_assistant",
            "Home Assistant page title or interface element",
        ))
    } else if title_is("plex")
        || title_is("plex web")
        || plex_header
        || server.is_some_and(|s| s.eq_ignore_ascii_case("Plex Media Server"))
    {
        Some((
            "Plex",
            "plex",
            "Plex page title or specific response header",
        ))
    } else {
        None
    };
    let (product_name, kind, mut evidence) = match product {
        Some((name, kind, evidence)) => (
            Some(name.to_owned()),
            Some(kind.to_owned()),
            vec![evidence.to_owned()],
        ),
        None => (None, None, vec![]),
    };
    let name = title
        .as_ref()
        .map(|t| t.chars().take(80).collect())
        .or(product_name);
    if title.is_some() {
        evidence.insert(0, "Service name from the page title".into());
    }
    if description.is_some() {
        evidence.push("Description from the page meta description".into());
    }
    Identification {
        name,
        kind,
        title,
        description,
        evidence,
        icons,
        base,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_suggestions_do_not_override_page_or_product_identity() {
        for (port, name) in [(22, "SSH"), (11434, "Ollama")] {
            let mut result = identify(b"", None, false);
            result.suggest_known_port(port);
            assert_eq!(result.name.as_deref(), Some(name));
            assert!(
                result.kind.is_none(),
                "A port suggestion is not product evidence"
            );
            let mut titled = identify(b"<title>My service</title>", None, false);
            titled.suggest_known_port(port);
            assert_eq!(titled.name.as_deref(), Some("My service"));
            let mut recognized = identify(b"<home-assistant></home-assistant>", None, false);
            recognized.suggest_known_port(port);
            assert_eq!(recognized.name.as_deref(), Some("Home Assistant"));
        }
        let mut unknown = identify(b"", None, false);
        unknown.suggest_known_port(12345);
        assert!(unknown.name.is_none());
    }

    #[test]
    fn identifies_products_from_their_ui_markers() {
        for (html, expected) in [
            ("<title>Jellyfin</title>", "jellyfin"),
            ("<script>window.grafanaBootData = {};</script>", "grafana"),
            ("<html ng-app=\"portainer\">", "portainer"),
            ("<home-assistant></home-assistant>", "home_assistant"),
            ("<title>Plex Web</title>", "plex"),
        ] {
            let result = identify(html.as_bytes(), None, false);
            assert_eq!(result.kind.as_deref(), Some(expected));
            assert!(!result.evidence.is_empty());
        }
    }

    #[test]
    fn generic_servers_and_articles_are_not_product_evidence() {
        let result = identify(
            b"<title>How to install Grafana</title><p>Jellyfin and Plex</p>",
            Some("nginx"),
            false,
        );
        assert!(result.kind.is_none());
    }

    #[test]
    fn page_titles_take_priority_and_decode_html_entities() {
        let result=identify(br#"<!-- <title>Wrong</title> --><title> My &amp; Grafana &#x1F4CA; &#169; </title><script>window.grafanaBootData = {};</script>"#,None,false);
        assert_eq!(result.name.as_deref(), Some("My & Grafana 📊 ©"));
        assert_eq!(result.kind.as_deref(), Some("grafana"));
    }

    #[test]
    fn product_names_are_a_fallback_when_the_title_is_empty() {
        let result = identify(
            b"<title> \n </title><script>window.grafanaBootData={};</script>",
            None,
            false,
        );
        assert_eq!(result.name.as_deref(), Some("Grafana"));
        let long = format!("<title>{}</title>", "é".repeat(200));
        let result = identify(long.as_bytes(), None, false);
        assert_eq!(result.name.unwrap().chars().count(), 80);
        assert_eq!(result.title.unwrap().chars().count(), 160);
    }

    #[test]
    fn primary_favicons_are_kept_after_many_touch_icons() {
        let html = format!(
            "{}<link rel=icon href=primary.png>",
            "<link rel=apple-touch-icon href=touch.png>".repeat(20)
        );
        let result = identify(html.as_bytes(), None, false);
        assert_eq!(
            result.icons.first().map(String::as_str),
            Some("primary.png")
        );
        assert_eq!(result.icons.len(), 8);
    }

    #[test]
    fn quoted_bootstrap_code_is_not_product_identity() {
        let result = identify(
            b"<title>Documentation</title><pre>window.grafanaBootData = {};</pre>",
            None,
            false,
        );
        assert!(result.kind.is_none());
    }

    #[test]
    fn favicon_links_accept_html_attribute_variants_and_base_paths() {
        let result=identify(br#"<base href='/ui/'><link href='touch.png' rel='apple-touch-icon'><LINK HREF="icon.svg?v=1&amp;x=2" REL="SHORTCUT ICON"><link rel=stylesheet href=ignore.css>"#,None,false);
        assert_eq!(result.base.as_deref(), Some("/ui/"));
        assert_eq!(result.icons, vec!["icon.svg?v=1&x=2", "touch.png"]);
    }

    #[test]
    fn descriptions_decode_entities_and_accept_attribute_order_and_case() {
        let result = identify(
            br#"<META CONTENT=' Metrics &amp; logs &#169;  for
 your home ' NAME='DESCRIPTION'><meta name=og:description content='Ignore'>"#,
            None,
            false,
        );
        assert_eq!(
            result.description.as_deref(),
            Some("Metrics & logs © for your home")
        );
        let empty = identify(b"<meta name=description content='  '><meta property='og:description' content='Not requested'>", None, false);
        assert!(empty.description.is_none());
        let long = format!("<meta name=description content='{}'>", "é".repeat(1100));
        assert_eq!(
            identify(long.as_bytes(), None, false)
                .description
                .unwrap()
                .chars()
                .count(),
            wakezilla_common::MAX_SERVICE_DESCRIPTION_CHARS
        );
    }
}
