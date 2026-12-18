//! Lectura de EPUB completamente en memoria: nada se escribe a disco.

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use roxmltree::{Document, Node, NodeId, ParsingOptions};
use serde::Serialize;
use zip::ZipArchive;

// Límites contra archivos maliciosos (bombas zip, respuestas gigantes).
const MAX_ENTRY: u64 = 15 * 1024 * 1024;
const MAX_OUTPUT: usize = 80 * 1024 * 1024;
const MAX_CHAPTERS: usize = 1000;
const MAX_DEPTH: usize = 200;
/// Mínimo de títulos seguidos, sin texto, para considerarlos un índice pegado al capítulo.
const OUTLINE_MIN: usize = 20;

#[derive(Serialize)]
pub struct Book {
    pub title: String,
    pub author: String,
    pub chapters: Vec<String>,
    pub toc: Vec<TocEntry>,
}

#[derive(Serialize)]
pub struct TocEntry {
    pub label: String,
    pub chapter: usize,
    pub anchor: Option<String>,
    pub depth: usize,
}

struct Item {
    path: String,
    media_type: String,
    properties: String,
}

type Zip<'a> = ZipArchive<Cursor<&'a [u8]>>;

fn read(zip: &mut Zip, path: &str) -> Result<Vec<u8>, String> {
    let file = zip
        .by_name(path)
        .map_err(|_| format!("Falta un archivo dentro del EPUB: {path}"))?;
    let mut buf = Vec::new();
    file.take(MAX_ENTRY + 1)
        .read_to_end(&mut buf)
        .map_err(|_| "El EPUB está dañado o protegido".to_string())?;
    if buf.len() as u64 > MAX_ENTRY {
        return Err("El EPUB contiene un archivo demasiado grande".into());
    }
    Ok(buf)
}

fn read_text(zip: &mut Zip, path: &str) -> Result<String, String> {
    let bytes = read(zip, path)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.trim_start_matches('\u{feff}').replace("&nbsp;", "&#160;"))
}

fn xml(text: &str) -> Result<Document<'_>, String> {
    let options = ParsingOptions {
        allow_dtd: true,
        nodes_limit: 300_000,
        ..Default::default()
    };
    Document::parse_with_options(text, options).map_err(|_| "El EPUB tiene XML inválido".into())
}

/// Resuelve `href` relativo al archivo `base`. Devuelve (ruta en el zip, ancla).
fn resolve(base: &str, href: &str) -> (String, Option<String>) {
    let (path, anchor) = match href.split_once('#') {
        Some((p, a)) => (p, Some(a.to_string())),
        None => (href, None),
    };
    if path.is_empty() {
        return (base.to_string(), anchor);
    }
    let path = percent_decode_str(path).decode_utf8_lossy();
    let mut parts: Vec<&str> = base.split('/').collect();
    parts.pop();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    (parts.join("/"), anchor)
}

fn elements<'a, 'i>(node: Node<'a, 'i>, name: &'a str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.descendants()
        .filter(move |n| n.is_element() && n.tag_name().name() == name)
}

fn text_of(node: Node) -> String {
    let text: String = node.descendants().filter_map(|n| n.is_text().then(|| n.text()).flatten()).collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn parse(data: &[u8]) -> Result<Book, String> {
    let mut zip = ZipArchive::new(Cursor::new(data)).map_err(|_| "No es un archivo EPUB válido")?;

    let container = read_text(&mut zip, "META-INF/container.xml")?;
    let opf_path = elements(xml(&container)?.root(), "rootfile")
        .find_map(|n| n.attribute("full-path").map(str::to_string))
        .ok_or("El EPUB no indica su índice de contenido")?;

    let opf_text = read_text(&mut zip, &opf_path)?;
    let opf = xml(&opf_text)?;
    let meta = |name| elements(opf.root(), name).next().map(text_of).filter(|s| !s.is_empty());
    let title = meta("title").unwrap_or_else(|| "Sin título".into());
    let author = meta("creator").unwrap_or_default();

    let manifest: HashMap<&str, Item> = elements(opf.root(), "item")
        .filter_map(|n| {
            Some((
                n.attribute("id")?,
                Item {
                    path: resolve(&opf_path, n.attribute("href")?).0,
                    media_type: n.attribute("media-type").unwrap_or("").to_string(),
                    properties: n.attribute("properties").unwrap_or("").to_string(),
                },
            ))
        })
        .collect();

    let spine: Vec<&str> = elements(opf.root(), "itemref")
        .filter_map(|n| manifest.get(n.attribute("idref")?))
        .map(|item| item.path.as_str())
        .collect();
    if spine.is_empty() || spine.len() > MAX_CHAPTERS {
        return Err("El EPUB no tiene capítulos legibles".into());
    }
    let index: HashMap<&str, usize> = spine.iter().enumerate().map(|(i, p)| (*p, i)).collect();

    let images: HashMap<&str, &str> = manifest
        .values()
        .filter(|i| i.media_type.starts_with("image/"))
        .map(|i| (i.path.as_str(), i.media_type.as_str()))
        .collect();

    let mut cleaner = ammonia::Builder::default();
    cleaner
        .add_tags(["section", "nav", "main"])
        .add_clean_content_tags(["title"])
        .add_generic_attributes(["id"])
        .add_url_schemes(["data"])
        // data: solo en imágenes, y las imágenes solo en data: (sin peticiones externas).
        .attribute_filter(|tag, attr, value| {
            let is_data = value.trim_start().to_ascii_lowercase().starts_with("data:");
            match (tag, attr) {
                ("img", "src") => is_data.then(|| value.into()),
                (_, "href" | "cite") if is_data => None,
                _ => Some(value.into()),
            }
        });

    let mut chapters = Vec::with_capacity(spine.len());
    let mut total = 0;
    let mut redirects = HashMap::new();
    for (number, path) in spine.iter().enumerate() {
        let source = read_text(&mut zip, path)?;
        let raw = match xml(&source) {
            Ok(doc) => {
                let body = elements(doc.root(), "body").next().unwrap_or(doc.root_element());
                let (skip, redirect) = outline(body);
                let mut writer = Writer {
                    skip: &skip,
                    redirect: &redirect,
                    zip: &mut zip,
                    images: &images,
                    index: &index,
                    base: path,
                    chapter: number,
                    out: String::new(),
                    budget: MAX_OUTPUT - total,
                };
                for child in body.children() {
                    writer.node(child, 0)?;
                }
                let out = writer.out;
                redirects.extend(
                    redirect.iter().map(|(a, b)| (anchor_id(number, a), anchor_id(number, b))),
                );
                out
            }
            // XHTML mal formado: se limpia tal cual (sin imágenes incrustadas).
            Err(_) => source,
        };
        let html = cleaner.clean(&raw).to_string();
        total += html.len();
        if total > MAX_OUTPUT {
            return Err("El libro es demasiado grande para mostrarlo".into());
        }
        chapters.push(html);
    }

    let mut toc = toc(&mut zip, &manifest, &index);
    for entry in &mut toc {
        if let Some(new) = entry.anchor.as_ref().and_then(|a| redirects.get(a)) {
            entry.anchor = Some(new.clone());
        }
    }
    Ok(Book { title, author, chapters, toc })
}

/// Reescribe el XHTML como HTML: incrusta imágenes y convierte enlaces internos.
struct Writer<'w, 'z> {
    zip: &'w mut Zip<'z>,
    images: &'w HashMap<&'w str, &'w str>,
    index: &'w HashMap<&'w str, usize>,
    base: &'w str,
    chapter: usize,
    out: String,
    budget: usize,
    skip: &'w HashSet<NodeId>,
    redirect: &'w HashMap<String, String>,
}

impl Writer<'_, '_> {
    fn node(&mut self, node: Node, depth: usize) -> Result<(), String> {
        if self.out.len() > self.budget {
            return Err("El libro es demasiado grande para mostrarlo".into());
        }
        if node.is_text() {
            escape(&mut self.out, node.text().unwrap_or(""));
            return Ok(());
        }
        if !node.is_element() || depth > MAX_DEPTH || self.skip.contains(&node.id()) {
            return Ok(());
        }
        let name = node.tag_name().name();
        if matches!(name, "script" | "style") {
            return Ok(());
        }
        // Las portadas suelen venir como <svg><image/></svg>.
        if name == "image" || name == "img" {
            let src = node
                .attributes()
                .find(|a| a.name() == "src" || a.name() == "href")
                .map(|a| a.value());
            let alt = node.attribute("alt").unwrap_or("");
            if let Some(src) = src {
                self.image(src, alt)?;
            }
            return Ok(());
        }

        let html = name != "svg";
        if html {
            self.out.push('<');
            self.out.push_str(name);
            for attr in node.attributes() {
                let value = match attr.name() {
                    "id" => Some(anchor_id(self.chapter, attr.value())),
                    "href" if name == "a" => self.link(attr.value()),
                    "title" | "alt" | "lang" | "colspan" | "rowspan" | "start" => {
                        Some(attr.value().to_string())
                    }
                    _ => None,
                };
                if let Some(value) = value {
                    self.out.push(' ');
                    self.out.push_str(attr.name());
                    self.out.push_str("=\"");
                    escape(&mut self.out, &value);
                    self.out.push('"');
                }
            }
            self.out.push('>');
        }
        for child in node.children() {
            self.node(child, depth + 1)?;
        }
        if html && !matches!(name, "br" | "hr" | "wbr" | "col") {
            self.out.push_str("</");
            self.out.push_str(name);
            self.out.push('>');
        }
        Ok(())
    }

    fn image(&mut self, src: &str, alt: &str) -> Result<(), String> {
        let (path, _) = resolve(self.base, src);
        let Some(&mime) = self.images.get(path.as_str()) else {
            return Ok(());
        };
        let Ok(bytes) = read(self.zip, &path) else {
            return Ok(());
        };
        if self.out.len() + bytes.len() / 3 * 4 > self.budget {
            return Err("El libro es demasiado grande para mostrarlo".into());
        }
        self.out.push_str("<img src=\"data:");
        escape(&mut self.out, mime);
        self.out.push_str(";base64,");
        STANDARD.encode_string(bytes, &mut self.out);
        self.out.push_str("\" alt=\"");
        escape(&mut self.out, alt);
        self.out.push_str("\">");
        Ok(())
    }

    fn link(&self, href: &str) -> Option<String> {
        if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("mailto:") {
            return Some(href.to_string());
        }
        let (path, anchor) = resolve(self.base, href);
        let chapter = *self.index.get(path.as_str())?;
        Some(match anchor {
            Some(a) => {
                let same = path == self.base;
                let a = self.redirect.get(&a).filter(|_| same).unwrap_or(&a);
                format!("#{}", anchor_id(chapter, a))
            }
            None => format!("#cap-{chapter}"),
        })
    }
}

fn anchor_id(chapter: usize, id: &str) -> String {
    format!("cap-{chapter}--{id}")
}

/// Algunos EPUB repiten al principio todos sus títulos, seguidos y sin texto. Devuelve los
/// nodos de esa lista que hay que omitir y, por cada ancla omitida, el ancla del título real.
fn outline(body: Node) -> (HashSet<NodeId>, HashMap<String, String>) {
    let mut container = body;
    loop {
        let mut children = container.children().filter(Node::is_element);
        match (children.next(), children.next()) {
            (Some(only), None) if matches!(only.tag_name().name(), "div" | "section") => container = only,
            _ => break,
        }
    }
    let is_heading = |n: &Node| matches!(n.tag_name().name(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
    let children: Vec<Node> = container.children().filter(Node::is_element).collect();
    let headings = children.iter().take_while(|n| is_heading(n)).count();
    // El texto real empieza donde reaparece el primer título.
    let run = children
        .first()
        .and_then(|first| {
            let first = text_of(*first);
            children[..headings].iter().skip(1).position(|n| text_of(*n) == first)
        })
        .map_or(headings, |i| i + 1);
    let (mut skip, mut redirect) = (HashSet::new(), HashMap::new());
    if run < OUTLINE_MIN {
        return (skip, redirect);
    }
    let mut later = HashMap::new();
    for node in children[run..].iter().filter(|n| is_heading(n)) {
        later.entry(text_of(*node)).or_insert(node.attribute("id"));
    }
    let target = |n: &Node| later.get(&text_of(*n)).copied();
    let repeated = children[..run].iter().filter(|n| target(n).is_some()).count();
    // Solo si casi todos vuelven a aparecer: entonces es una lista, no contenido. Se quita
    // entera, incluidos los títulos viejos que ya no coinciden con ningún capítulo.
    if repeated * 5 >= run * 4 {
        for node in &children[..run] {
            skip.insert(node.id());
            if let (Some(old), Some(Some(new))) = (node.attribute("id"), target(node)) {
                redirect.insert(old.to_string(), new.to_string());
            }
        }
    }
    (skip, redirect)
}

fn escape(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

/// Índice del libro: `nav` (EPUB 3) o `ncx` (EPUB 2). Si falla, queda vacío.
fn toc(zip: &mut Zip, manifest: &HashMap<&str, Item>, index: &HashMap<&str, usize>) -> Vec<TocEntry> {
    let mut entries = Vec::new();
    let nav = manifest
        .values()
        .find(|i| i.properties.split_whitespace().any(|p| p == "nav"));
    let ncx = manifest
        .values()
        .find(|i| i.media_type == "application/x-dtbncx+xml");
    let mut seen = HashSet::new();

    for (item, is_nav) in [(nav, true), (ncx, false)] {
        let Some(item) = item else { continue };
        let Ok(text) = read_text(zip, &item.path) else { continue };
        let Ok(doc) = xml(&text) else { continue };
        let mut push = |label: String, href: &str, depth: usize| {
            let (path, anchor) = resolve(&item.path, href);
            if let Some(&chapter) = index.get(path.as_str())
                && !label.is_empty()
                && seen.insert((label.clone(), chapter, anchor.clone()))
                && entries.len() < 5000
            {
                let anchor = anchor.map(|a| anchor_id(chapter, &a));
                entries.push(TocEntry { label, chapter, anchor, depth: depth.min(5) });
            }
        };
        if is_nav {
            let navs: Vec<_> = elements(doc.root(), "nav").collect();
            let main = navs
                .iter()
                .find(|n| n.attributes().any(|a| a.name() == "type" && a.value() == "toc"))
                .or(navs.first());
            if let Some(&main) = main {
                for a in elements(main, "a") {
                    let depth = a.ancestors().filter(|n| n.tag_name().name() == "ol").count();
                    if let Some(href) = a.attribute("href") {
                        push(text_of(a), href, depth.saturating_sub(1));
                    }
                }
            }
        } else {
            for point in elements(doc.root(), "navPoint") {
                let depth = point.ancestors().filter(|n| n.tag_name().name() == "navPoint").count();
                let child = |name| point.children().find(|n| n.tag_name().name() == name);
                let label = child("navLabel").map(text_of).unwrap_or_default();
                if let Some(src) = child("content").and_then(|c| c.attribute("src")) {
                    push(label, src, depth.saturating_sub(1));
                }
            }
        }
        if !entries.is_empty() {
            break;
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn epub(chapter: &str) -> Vec<u8> {
        let files = [
            ("META-INF/container.xml", r#"<container><rootfiles><rootfile full-path="O/b.opf"/></rootfiles></container>"#),
            ("O/b.opf", r#"<package><metadata><title>Prueba</title><creator>Ana</creator></metadata>
                <manifest><item id="c" href="c.xhtml" media-type="application/xhtml+xml"/>
                <item id="i" href="img/a.png" media-type="image/png"/>
                <item id="n" href="n.ncx" media-type="application/x-dtbncx+xml"/></manifest>
                <spine><itemref idref="c"/></spine></package>"#),
            ("O/n.ncx", r#"<ncx><navMap><navPoint><navLabel><text>Uno</text></navLabel><content src="c.xhtml#x"/></navPoint></navMap></ncx>"#),
            ("O/c.xhtml", chapter),
            ("O/img/a.png", "PNG"),
        ];
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in files {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn lee_metadatos_imagenes_e_indice() {
        let book = parse(&epub(
            r##"<html><head><title/></head><body><a id="x"/><p>Hola&nbsp;mundo</p>
            <img src="img/a.png"/><a href="#x">ir</a></body></html>"##,
        ))
        .unwrap();
        assert_eq!((book.title.as_str(), book.author.as_str()), ("Prueba", "Ana"));
        let html = &book.chapters[0];
        assert!(html.contains("data:image/png;base64,UE5H"), "{html}");
        assert!(html.contains("href=\"#cap-0--x\""), "{html}");
        assert!(html.contains("Hola\u{a0}mundo") || html.contains("Hola&nbsp;mundo"), "{html}");
        assert_eq!(book.toc[0].anchor.as_deref(), Some("cap-0--x"));
    }

    #[test]
    fn omite_el_indice_repetido_al_principio() {
        let titles: String = (0..25).map(|i| format!(r#"<h2 id="x{i}">T{i}</h2>"#)).collect();
        let real: String = (0..25).map(|i| format!(r#"<h2 id="r{i}">T{i}</h2><p>texto {i}</p>"#)).collect();
        // El índice del libro apunta a "x", el título repetido.
        let titles = titles.replace(r#"id="x0""#, r#"id="x""#);
        let book = parse(&epub(&format!("<html><body><section>{titles}{real}</section></body></html>"))).unwrap();
        assert_eq!(book.chapters[0].matches("<h2").count(), 25);
        assert_eq!(book.toc[0].anchor.as_deref(), Some("cap-0--r0"));

        // Sin repetición posterior no se toca nada.
        let book = parse(&epub(&format!("<html><body>{titles}<p>fin</p></body></html>"))).unwrap();
        assert_eq!(book.chapters[0].matches("<h2").count(), 25);
    }

    #[test]
    fn elimina_contenido_peligroso() {
        for chapter in [
            r#"<html><body><script>alert(1)</script><p onclick="x()">a</p>
               <a href="javascript:alert(1)">b</a><img src="http://rastreo.example/p.png"/></body></html>"#,
            // Mal formado: pasa por la ruta alternativa.
            r#"<p onclick="x()">a<script>alert(1)</script><img src="http://rastreo.example/p.png">
               <a href="data:text/html,x">b</a>"#,
        ] {
            let html = parse(&epub(chapter)).unwrap().chapters.remove(0);
            for bad in ["script", "alert", "onclick", "rastreo", "data:text"] {
                assert!(!html.contains(bad), "{bad}: {html}");
            }
        }
    }

    #[test]
    fn anidado_extremo_no_tumba_el_proceso() {
        let n = 50_000;
        let chapter = format!("<html><body>{}{}</body></html>", "<div>".repeat(n), "</div>".repeat(n));
        let _ = std::thread::spawn(move || parse(&epub(&chapter)).map(|_| ()))
            .join()
            .unwrap();
    }

    #[test]
    fn rechaza_archivos_que_no_son_epub() {
        assert!(parse(b"hola").is_err());
    }
}
