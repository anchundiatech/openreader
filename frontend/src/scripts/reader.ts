// Todo el estado vive en memoria: no se usan cookies, localStorage ni IndexedDB.
type TocEntry = { label: string; chapter: number; anchor: string | null; depth: number };
type Book = { title: string; author: string; chapters: string[]; toc: TocEntry[] };

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

const input = $<HTMLInputElement>('archivo');
const cover = $('tapa');
const status = $('estado');
const home = $('inicio');
const reader = $('lector');
const volume = $('libro');
const box = $('caja');
const content = $('contenido');
const tocPanel = $('indice');
const tocButton = $('ver-indice');
const searchPanel = $('busqueda');
const searchButton = $('ver-busqueda');
const queryInput = $<HTMLInputElement>('consulta');
const results = $('resultados');
const previous = $<HTMLButtonElement>('anterior');
const next = $<HTMLButtonElement>('siguiente');

let book: Book | null = null;
let entries: TocEntry[] = [];
let entryPages: { entry: TocEntry; page: number }[] = []; // entradas del índice en esta sección
let weights: number[] = []; // largo del texto de cada sección, para calcular el avance
let chapter = 0;
let spread = 0; // doble página (o página, en pantallas estrechas) visible
let spreads = 1;
let pages = 1;
let perSpread = 1;
let step = 0; // desplazamiento en píxeles de una doble página a la siguiente
let fontSize = 1.1;

/** Columna (página) en la que empieza un elemento o un fragmento de texto. */
function pageOf(element: Element | Range): number {
  const rect = element.getClientRects()[0];
  if (!rect) return 0;
  const offset = rect.left - content.getBoundingClientRect().left;
  return Math.max(0, Math.floor((offset + 1) / (step / perSpread)));
}

/** Reparte la sección actual en páginas del tamaño de la hoja. */
function paginate() {
  const width = Math.floor(box.clientWidth);
  const height = Math.floor(box.clientHeight);
  if (!width || !height) return;

  perSpread = volume.classList.contains('doble') ? 2 : 1;
  const gap = parseFloat(getComputedStyle(volume).getPropertyValue('--margen'));
  const column = Math.floor((width - gap * (perSpread - 1)) / perSpread);
  step = (column + gap) * perSpread;

  content.style.width = `${column * perSpread + gap * (perSpread - 1)}px`;
  content.style.height = `${height}px`;
  content.style.columnCount = String(perSpread);
  content.style.columnGap = `${gap}px`;
  content.style.setProperty('--alto', `${height}px`);

  const end = document.createElement('span');
  content.append(end);
  pages = pageOf(end) + 1;
  end.remove();
  spreads = Math.ceil(pages / perSpread);

  entryPages = entries
    .filter((entry) => entry.chapter === chapter)
    .map((entry) => {
      const target = entry.anchor ? document.getElementById(entry.anchor) : null;
      return { entry, page: target ? pageOf(target) : 0 };
    });
}

/** Entrada del índice en la que está el lector. */
function currentEntry(): TocEntry | undefined {
  const lastVisible = (spread + 1) * perSpread - 1;
  return (
    entryPages.findLast((e) => e.page <= lastVisible)?.entry ??
    entries.findLast((e) => e.chapter < chapter)
  );
}

function update(animate: boolean) {
  if (!book) return;
  spread = Math.min(Math.max(spread, 0), spreads - 1);
  content.classList.toggle('animado', animate);
  content.style.transform = `translateX(${-spread * step}px)`;

  const first = spread * perSpread + 1;
  $('folio-izq').textContent = String(first);
  $('folio-der').textContent = perSpread === 2 && first < pages ? String(first + 1) : '';

  const total = weights.reduce((sum, w) => sum + w, 0);
  const read = weights.slice(0, chapter).reduce((sum, w) => sum + w, 0);
  const progress = (read + weights[chapter] * ((spread + 1) / spreads)) / total;
  $('cinta').style.setProperty('--avance', String(progress));

  $('cabecera-seccion').textContent = currentEntry()?.label ?? '';
  $('posicion').textContent = `Sección ${chapter + 1} de ${book.chapters.length} · ${Math.round(progress * 100)} %`;
  previous.disabled = chapter === 0 && spread === 0;
  next.disabled = chapter === book.chapters.length - 1 && spread === spreads - 1;
}

type Locate = () => Element | Range | null;

function show(target: number, anchor?: string | null, atEnd = false, locate?: Locate) {
  if (!book || target < 0 || target >= book.chapters.length) return;
  chapter = target;
  // HTML ya saneado por el servidor (ammonia).
  content.innerHTML = book.chapters[chapter];
  for (const link of content.querySelectorAll<HTMLAnchorElement>('a[href^="http"]')) {
    link.target = '_blank';
  }
  CSS.highlights?.delete('busqueda');
  paginate();
  const element = locate ? locate() : anchor ? document.getElementById(anchor) : null;
  spread = element ? Math.floor(pageOf(element) / perSpread) : atEnd ? spreads - 1 : 0;
  update(false);

  // Las imágenes cambian la paginación cuando terminan de decodificarse.
  const images = [...content.querySelectorAll('img')];
  if (!images.length) return;
  const shown = chapter;
  const initial = spread;
  Promise.allSettled(images.map((image) => image.decode())).then(() => {
    if (chapter !== shown) return;
    const untouched = spread === initial;
    paginate();
    if (untouched && element) spread = Math.floor(pageOf(element) / perSpread);
    else if (untouched && atEnd) spread = spreads - 1;
    update(false);
  });
}

function turn(direction: 1 | -1) {
  if (!book) return;
  const target = spread + direction;
  if (target >= 0 && target < spreads) {
    spread = target;
    update(true);
  } else {
    show(chapter + direction, null, direction < 0);
  }
}

/** Vuelve a paginar conservando aproximadamente el punto de lectura. */
function reflow() {
  if (!book) return;
  const ratio = spread / spreads;
  // Dos páginas solo si cada una queda cómoda de leer.
  volume.classList.toggle('doble', $('mesa').clientWidth >= 880);
  paginate();
  spread = Math.round(ratio * spreads);
  update(false);
}

// Búsqueda: todo ocurre en el navegador, sobre el libro que ya está en memoria.
type Section = { text: string; plain: string; headings: { at: number; label: string }[] };
let sections: Section[] = [];

const MAX_RESULTS = 200;

/** Minúsculas y sin tildes, conservando la posición de cada carácter. */
const fold = (text: string) =>
  text.replace(/[^]/g, (c) => c.normalize('NFD')[0].toLowerCase()[0]);

function textNodes(root: Node): Text[] {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const nodes: Text[] = [];
  while (walker.nextNode()) nodes.push(walker.currentNode as Text);
  return nodes;
}

function readSection(html: string): Section {
  const template = document.createElement('template'); // inerte: no carga imágenes
  template.innerHTML = html;
  let text = '';
  const headings: Section['headings'] = [];
  let last: Element | null = null;
  for (const node of textNodes(template.content)) {
    const heading = node.parentElement?.closest('h1, h2, h3, h4, h5, h6') ?? null;
    if (heading && heading !== last) {
      headings.push({ at: text.length, label: heading.textContent!.trim() });
      last = heading;
    }
    text += node.data;
  }
  return { text, plain: fold(text), headings };
}

/** Rango que ocupa en la página el texto que empieza en la posición `at`. */
function rangeAt(at: number, length: number): Range | null {
  const range = document.createRange();
  let offset = 0;
  let started = false;
  for (const node of textNodes(content)) {
    const end = offset + node.length;
    if (!started && at < end) {
      range.setStart(node, at - offset);
      started = true;
    }
    if (started && at + length <= end) {
      range.setEnd(node, at + length - offset);
      return range;
    }
    offset = end;
  }
  return null;
}

function goToMatch(target: number, at: number, length: number) {
  let range: Range | null = null;
  show(target, null, false, () => (range = rangeAt(at, length)));
  if (range && CSS.highlights) CSS.highlights.set('busqueda', new Highlight(range));
}

function search() {
  const query = fold(queryInput.value.trim());
  results.replaceChildren();
  if (!book || query.length < 2) {
    $('cuenta').textContent = '';
    return;
  }
  if (!sections.length) sections = book.chapters.map(readSection);

  let found = 0;
  for (const [index, section] of sections.entries()) {
    for (let at = section.plain.indexOf(query); at >= 0; at = section.plain.indexOf(query, at + query.length)) {
      if (++found > MAX_RESULTS) continue;
      const button = document.createElement('button');
      const where = document.createElement('small');
      where.textContent = section.headings.findLast((h) => h.at <= at)?.label ?? `Sección ${index + 1}`;
      const mark = document.createElement('mark');
      mark.textContent = section.text.slice(at, at + query.length);
      button.append(where, '…', section.text.slice(Math.max(0, at - 40), at), mark,
        section.text.slice(at + query.length, at + query.length + 60), '…');
      button.onclick = () => {
        showSearch(false);
        goToMatch(index, at, query.length);
        content.focus({ preventScroll: true });
      };
      results.append(button);
    }
  }
  $('cuenta').textContent =
    found === 0 ? 'Sin resultados'
    : found > MAX_RESULTS ? `${found} resultados, se muestran ${MAX_RESULTS}`
    : found === 1 ? '1 resultado'
    : `${found} resultados`;
}

function showSearch(open: boolean) {
  if (open) showToc(false);
  searchPanel.hidden = !open;
  searchButton.setAttribute('aria-expanded', String(open));
  if (open) queryInput.select();
}

function showToc(open: boolean) {
  if (open) showSearch(false);
  tocPanel.hidden = !open;
  tocButton.setAttribute('aria-expanded', String(open));
  if (!open) return;
  const current = currentEntry();
  for (const [i, button] of [...tocPanel.querySelectorAll('button')].entries()) {
    button.toggleAttribute('aria-current', entries[i] === current);
  }
  (tocPanel.querySelector<HTMLButtonElement>('[aria-current]') ?? tocPanel.querySelector('button'))?.focus();
}

function render(data: Book) {
  book = data;
  weights = data.chapters.map((html) => html.replace(/<[^>]*>/g, '').length + 200);
  $('titulo').textContent = data.title;
  $('cabecera-titulo').textContent = data.title;
  $('autor').textContent = data.author;
  document.title = `${data.title} · OpenReader`;

  entries = data.toc.length
    ? data.toc
    : data.chapters.map((_, i) => ({ label: `Sección ${i + 1}`, chapter: i, anchor: null, depth: 0 }));
  const heading = document.createElement('h2');
  heading.textContent = 'Índice';
  tocPanel.replaceChildren(
    heading,
    ...entries.map((entry) => {
      const button = document.createElement('button');
      button.textContent = entry.label;
      button.style.paddingLeft = `${24 + entry.depth * 16}px`;
      button.onclick = () => {
        showToc(false);
        show(entry.chapter, entry.anchor);
        content.focus({ preventScroll: true });
      };
      return button;
    }),
  );

  home.hidden = true;
  reader.hidden = false;
  volume.classList.toggle('doble', $('mesa').clientWidth >= 880);
  show(0);
}

let loading = false;

async function open(file: File) {
  if (loading) return;
  if (file.size > 30 * 1024 * 1024) {
    status.textContent = 'El archivo supera los 30 MB.';
    return;
  }
  loading = true;
  status.textContent = 'Abriendo libro…';
  try {
    const response = await fetch('/api/epub', {
      method: 'POST',
      headers: { 'Content-Type': 'application/epub+zip' },
      body: file,
    });
    const data = await response.json().catch(() => null);
    if (!response.ok || !data) throw new Error(data?.error ?? 'No se pudo abrir el libro.');
    await document.fonts.ready;
    status.textContent = '';
    render(data);
  } catch (error) {
    status.textContent =
      error instanceof TypeError ? 'No hay conexión con el servidor.' : (error as Error).message;
  } finally {
    loading = false;
    input.value = '';
  }
}

input.onchange = () => input.files?.[0] && open(input.files[0]);

// Se captura en toda la ventana para que soltar fuera de la tapa no descargue el archivo.
window.addEventListener('dragover', (event) => {
  event.preventDefault();
  cover.classList.add('activa');
});
window.addEventListener('dragleave', () => cover.classList.remove('activa'));
window.addEventListener('drop', (event) => {
  event.preventDefault();
  cover.classList.remove('activa');
  const file = event.dataTransfer?.files[0];
  if (file && !home.hidden) open(file);
});

previous.onclick = () => turn(-1);
next.onclick = () => turn(1);
tocButton.onclick = () => showToc(tocPanel.hidden);
searchButton.onclick = () => showSearch(searchPanel.hidden);

let typing: number | undefined;
queryInput.oninput = () => {
  clearTimeout(typing);
  typing = window.setTimeout(search, 200);
};

const fonts: Record<string, string> = {
  literata: "'Literata Variable', Georgia, serif",
  clasica: "Georgia, 'Times New Roman', serif",
  palo: 'system-ui, sans-serif',
};
function onChoice(name: string, apply: (value: string) => void) {
  for (const radio of document.querySelectorAll<HTMLInputElement>(`input[name="${name}"]`)) {
    radio.onchange = () => apply(radio.value);
  }
}
onChoice('letra', (value) => {
  content.style.fontFamily = fonts[value];
  reflow();
});
onChoice('linea', (value) => {
  content.style.lineHeight = value;
  reflow();
});
onChoice('tema', (value) => (document.documentElement.dataset.theme = value));

// Deslizar con el dedo, o tocar los bordes de la hoja.
let start: { x: number; y: number } | null = null;
let swiped = false;
volume.addEventListener('pointerdown', (event) => {
  start = { x: event.clientX, y: event.clientY };
  swiped = false;
});
volume.addEventListener('pointercancel', () => (start = null));
volume.addEventListener('pointerup', (event) => {
  if (!start || event.pointerType === 'mouse') return;
  const dx = event.clientX - start.x;
  if (Math.abs(dx) > 48 && Math.abs(dx) > Math.abs(event.clientY - start.y)) {
    swiped = true;
    turn(dx < 0 ? 1 : -1);
  }
});
volume.addEventListener('click', (event) => {
  if (!tocPanel.hidden || !searchPanel.hidden) {
    showToc(false);
    showSearch(false);
    return;
  }
  const link = (event.target as Element).closest('a');
  if (link) {
    // Enlaces internos del libro (notas, referencias).
    const href = link.getAttribute('href');
    const match = href?.match(/^#cap-(\d+)(--.*)?$/);
    if (!match) return;
    event.preventDefault();
    show(Number(match[1]), match[2] ? href!.slice(1) : null);
    return;
  }
  if (swiped || !window.getSelection()?.isCollapsed) return;
  const rect = volume.getBoundingClientRect();
  const x = (event.clientX - rect.left) / rect.width;
  if (x < 0.2) turn(-1);
  if (x > 0.8) turn(1);
});

// Al tabular hasta un enlace de otra página, se pasa a esa página.
content.addEventListener('focusin', (event) => {
  if (event.target === content || !(event.target as Element).matches(':focus-visible')) return;
  spread = Math.floor(pageOf(event.target as Element) / perSpread);
  update(true);
});

function resize(delta: number) {
  fontSize = Math.min(1.7, Math.max(0.9, fontSize + delta));
  content.style.fontSize = `${fontSize}rem`;
  reflow();
}
$('menor').onclick = () => resize(-0.1);
$('mayor').onclick = () => resize(0.1);

$('cerrar').onclick = () => location.reload();

new ResizeObserver(reflow).observe($('mesa'));

window.addEventListener('keydown', (event) => {
  if (!book) return;
  if (event.key === 'Escape') {
    showToc(false);
    showSearch(false);
    return;
  }
  // El buscador del navegador no sirve con el texto repartido en páginas.
  if ((event.ctrlKey || event.metaKey) && event.key === 'f') {
    event.preventDefault();
    return showSearch(true);
  }
  const target = event.target as Element;
  if (!tocPanel.hidden || !searchPanel.hidden || target.closest('input, [popover]')) return;
  const space = event.key === ' ' && !target.closest('button, a');
  if (event.key === 'ArrowRight' || event.key === 'PageDown' || space) {
    event.preventDefault();
    turn(1);
  }
  if (event.key === 'ArrowLeft' || event.key === 'PageUp') {
    event.preventDefault();
    turn(-1);
  }
});
