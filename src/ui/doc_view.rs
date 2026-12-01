//! Documenti sulla lavagna: import (anche trascinando il file sulla finestra),
//! pagine come sfondo, firma registrata e posizionabile, PDF firmato.

use super::{file_stem, Action, App};
use crate::document::{self, Document};
use crate::export;
use crate::i18n;
use crate::scene::{PageBg, PageGeom, Scene};
use crate::signature::Signature;
use crate::stroke::Stroke;
use eframe::egui;
use egui_phosphor::regular as ic;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Move,
    Resize,
}

/// Cosa si sta posando sulla pagina.
#[allow(clippy::large_enum_variant)] // uno solo per volta
pub(super) enum Placing {
    /// La firma registrata.
    Sig(Signature),
    /// Un timbro aziendale (`saved`: quale dell'elenco, per ricordarne le regolazioni).
    /// `start`: com'era comparso (già con le piccole variazioni di ogni
    /// timbrata), per salvare solo quello che l'utente cambia a mano.
    Seal {
        spec: crate::stamp::StampSpec,
        saved: Option<usize>,
        start: crate::stamp::StampStyle,
    },
}

/// Firma o timbro in corso di posizionamento.
pub(super) struct Stamp {
    pub(super) what: Placing,
    /// u, v, larghezza, altezza sulla pagina (0..1).
    rect: [f32; 4],
    drag: Option<Drag>,
}

pub(super) struct DocUi {
    pub doc: Option<Document>,
    /// Tratti della lavagna mentre è aperto un documento.
    /// La lavagna messa da parte mentre al centro c'è un documento: tratti
    /// e grafico dell'AI.
    board_stash: Option<(Vec<Stroke>, Option<PageBg>)>,
    tex: HashMap<String, egui::TextureHandle>,
    saved_rev: u64,
    last_save: Instant,
    pub importing: bool,
    import_tx: std::sync::mpsc::Sender<Result<Document, String>>,
    import_rx: std::sync::mpsc::Receiver<Result<Document, String>>,
    pub stamp: Option<Stamp>,
    /// Firme e timbri proposti dalla chat, dopo quello in prova: la pagina e la posa.
    pub proposed: std::collections::VecDeque<(usize, Stamp)>,
    /// La finestra «Firma digitale», se aperta.
    pub firma: Option<super::firmadig_ui::FirmaForm>,
    /// La finestra con chi ha firmato il documento aperto (venuto da un `.p7m`).
    pub signed_info: bool,
    /// Registrazione della firma: tratti e sfondo da rimettere dopo.
    pub capture: Option<(Vec<Stroke>, Option<PageBg>)>,
    pub signature: Option<Signature>,
    pub last_export: Option<PathBuf>,
    /// Rettangolo della pagina sullo schermo nell'ultimo fotogramma.
    pub last_page: egui::Rect,
    /// Fusione sfondo + evidenziature preparata in un thread: (chiave, immagine).
    comp_tx: std::sync::mpsc::Sender<(String, egui::ColorImage)>,
    comp_rx: std::sync::mpsc::Receiver<(String, egui::ColorImage)>,
    comp_pending: Option<String>,
    /// Schede dei documenti aperti in questa sessione: (id, titolo).
    pub tabs: Vec<(String, String)>,
    /// Zona della lavagna sullo schermo nell'ultimo fotogramma.
    pub last_view: egui::Rect,
    /// Chi disegna nitide le pagine del documento aperto (WordCraft o PdfCraft).
    renderer: Option<(String, crate::docrender::Renderer)>,
    /// La parte visibile della pagina, disegnata alla risoluzione dello
    /// schermo: chiave, pagina, zona (frazioni della pagina) e immagine.
    /// Più quando è arrivata (compare con una breve dissolvenza).
    detail: Option<(String, usize, [f32; 4], egui::TextureHandle, Instant)>,
    /// Zona voluta e da quando (si disegna quando zoom e scorrimento si fermano).
    detail_want: Option<(String, Instant)>,
    detail_pending: bool,
}

/// Immagini delle pagine: lineari e con le mipmap, così rimpicciolite non
/// perdono pezzi delle lettere (senza mipmap il testo fine si sgrana).
fn page_tex_options() -> egui::TextureOptions {
    egui::TextureOptions {
        mipmap_mode: Some(egui::TextureFilter::Linear),
        ..egui::TextureOptions::LINEAR
    }
}

/// Lato massimo (pixel) della parte nitida della pagina.
const DETAIL_MAX: f32 = 4096.0;

impl DocUi {
    /// La lavagna messa da parte mentre al centro c'è un documento.
    pub(super) fn board_stash_ref(&self) -> Option<&(Vec<Stroke>, Option<PageBg>)> {
        self.board_stash.as_ref()
    }

    pub fn new() -> Self {
        let (import_tx, import_rx) = std::sync::mpsc::channel();
        let (comp_tx, comp_rx) = std::sync::mpsc::channel();
        Self {
            last_view: egui::Rect::NOTHING,
            renderer: None,
            detail: None,
            detail_want: None,
            detail_pending: false,
            doc: None,
            board_stash: None,
            tex: HashMap::new(),
            saved_rev: 0,
            last_save: Instant::now(),
            importing: false,
            import_tx,
            import_rx,
            stamp: None,
            proposed: Default::default(),
            firma: None,
            signed_info: false,
            capture: None,
            signature: Signature::load(),
            last_export: None,
            last_page: egui::Rect::NOTHING,
            comp_tx,
            comp_rx,
            comp_pending: None,
            tabs: Vec::new(),
        }
    }
}

pub(super) enum DocAction {
    OpenDialog,
    OpenRecent(String),
    Page(usize),
    SaveSigned,
    /// Stampa il documento con la scrittura.
    Print,
    /// Sposta il documento nel cestino dei documenti.
    Trash(String),
    Close,
    StartCapture,
    SaveCapture,
    CancelCapture,
    InsertSignature,
    ApplyStamp,
    CancelStamp,
    /// Posa il timbro n. dell'elenco.
    PlaceSeal(usize),
    /// Posa «data e luogo» (città e inchiostro del timbro n., o solo la data).
    PlaceDate(Option<usize>),
    /// Regola il timbro che si sta posando.
    Seal(super::timbro_ui::SealEdit),
    /// Colore (Some(None) = quello originale) o intensità della firma che si sta posando.
    SigLook {
        color: Option<Option<crate::stroke::Rgb>>,
        intensity: Option<f32>,
    },
    /// La finestra dei timbri (su quale).
    StampWindow(Option<usize>),
    OpenLastExport,
    /// Chi ha firmato il documento (venuto da un `.p7m`): mostra o nasconde la finestra.
    SignedInfo,
    /// Salva il documento dentro la busta `.p7m`, senza firma, dove si sceglie.
    ExtractSigned,
    /// Scheda «Lavagna»: chiude il documento (la sua scheda resta).
    TabBoard,
    /// ✕ su una scheda: chiude il documento se è quello aperto e toglie la scheda.
    CloseTab(String),
}

/// Cosa si trascina da una scheda sulla chat AI.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ChatDrag {
    Board,
    /// Documento: id e titolo.
    Doc(String, String),
}

fn doc(a: DocAction) -> Action {
    Action::Doc(a)
}

impl App {
    /// Avvia l'import in un thread (la conversione può richiedere qualche secondo).
    pub(super) fn start_import(&mut self, path: PathBuf) {
        if self.docui.importing {
            return;
        }
        self.docui.importing = true;
        self.status = format!(
            "Importo «{}»…",
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
        let tx = self.docui.import_tx.clone();
        std::thread::spawn(move || {
            let r =
                crate::platform::guarded(|| Document::import(&path).map_err(|e| format!("{e:#}")))
                    .and_then(|r| r);
            let _ = tx.send(r);
        });
    }

    /// Copia i tratti della lavagna nella pagina corrente del documento.
    fn sync_doc_strokes(&mut self) {
        if self.docui.capture.is_some() {
            return;
        }
        let strokes = self.hub.lock().drawing.strokes.clone();
        if let Some(d) = &mut self.docui.doc {
            if let Some(p) = d.pages.get_mut(d.current) {
                p.strokes = strokes;
            }
        }
    }

    pub(super) fn save_doc(&mut self) {
        self.sync_doc_strokes();
        if let Some(d) = &self.docui.doc {
            if let Err(e) = d.save() {
                self.status = format!("⚠ salvataggio documento: {e}");
            }
        }
        self.docui.saved_rev = self.hub.lock().rev;
        self.docui.last_save = Instant::now();
    }

    pub(super) fn save_doc_on_exit(&mut self) {
        if self.docui.doc.is_some() {
            self.save_doc();
        }
    }

    /// La geometria dei tratti qui (rotazione del foglio e misure del pad).
    fn doc_geom(&self) -> crate::docstore::PadGeom {
        let s = self.hub.lock();
        crate::document::geom_for(s.view, &s.drawing)
    }

    /// Il telefono ha cambiato dei documenti: quello aperto si riapre (se qui
    /// non ci sono tratti ancora da salvare), quelli tolti si chiudono.
    pub(super) fn docs_changed_by_phone(&mut self) {
        self.docui.tabs.retain(|(id, _)| {
            std::path::Path::new(crate::document::DOC_DIR)
                .join(id)
                .join("doc.json")
                .exists()
        });
        let Some(d) = &self.docui.doc else { return };
        let (id, cur) = (d.id.clone(), d.current);
        if !d.dir.join("doc.json").exists() {
            self.close_doc();
            self.status = "Il documento è stato spostato nel cestino dal telefono.".into();
            return;
        }
        if self.hub.lock().rev != self.docui.saved_rev {
            return;
        }
        if let Ok(mut nd) = Document::open_for(&id, self.doc_geom()) {
            nd.current = cur.min(nd.pages.len().saturating_sub(1));
            let cur = nd.current;
            self.docui.doc = Some(nd);
            self.docui.tex.clear();
            self.docui.renderer = None;
            self.docui.detail = None;
            self.docui.detail_want = None;
            self.load_page(cur);
        }
    }

    fn open_doc(&mut self, mut d: Document) {
        if d.pad.is_none() {
            d.pad = Some(self.doc_geom());
        }
        if self.docui.doc.is_some() {
            self.save_doc();
        } else {
            let s = self.hub.lock();
            let chart = s.bg.clone().filter(|b| b.is_chart());
            self.docui.board_stash = Some((s.drawing.strokes.clone(), chart));
        }
        self.docui.stamp = None;
        self.docui.proposed.clear();
        if !self.docui.tabs.iter().any(|(id, _)| id == &d.id) {
            self.docui.tabs.push((d.id.clone(), d.title.clone()));
        }
        let n = d.pages.len();
        let title = d.title.clone();
        let cur = d.current;
        // venuto da un .p7m: subito chi l'ha firmato e com'è la firma
        self.docui.signed_info = d.signed.is_some();
        self.docui.doc = Some(d);
        self.docui.tex.clear();
        // load_page, non show_page: la lavagna attuale non va copiata nel documento.
        self.load_page(cur);
        self.mode = super::Mode::Board;
        let pagine = if n == 1 {
            "1 pagina".to_string()
        } else {
            format!("{n} pagine")
        };
        let salva = if self
            .docui
            .doc
            .as_ref()
            .is_some_and(|d| d.original.is_some())
        {
            "Salva Word"
        } else {
            "Salva PDF"
        };
        self.status = format!("«{title}» ({pagine}): scrivi e firma sul pad, compare sul documento. Poi «{salva}» (scheda Documento o Cmd+Shift+S).");
        // Pad non collegato: prova a collegarlo da solo.
        if !self.live_on {
            let _ = self.cmd_tx.send(crate::actor::UiCmd::Connect);
        }
    }

    /// La chat AI ha cambiato il documento in `dir`: se è quello aperto, lo si
    /// riapre (pagine nuove, stessi tratti) restando sulla stessa pagina.
    pub(super) fn doc_changed_by_ai(&mut self, dir: PathBuf) {
        if self.docui.doc.as_ref().is_none_or(|d| d.dir != dir) {
            return;
        }
        self.sync_doc_strokes();
        self.save_doc();
        let Some(d) = &self.docui.doc else { return };
        let (id, cur) = (d.id.clone(), d.current);
        match Document::open_for(&id, self.doc_geom()) {
            Ok(mut nd) => {
                nd.current = cur.min(nd.pages.len().saturating_sub(1));
                let cur = nd.current;
                self.docui.doc = Some(nd);
                self.docui.tex.clear();
                self.docui.renderer = None;
                self.docui.detail = None;
                self.docui.detail_want = None;
                self.load_page(cur);
                self.set_chat_context_from_doc();
                self.status =
                    "Documento aggiornato dalla chat AI (si può annullare dalla chat).".into();
            }
            Err(e) => self.status = format!("⚠ documento modificato dalla chat: {e:#}"),
        }
    }

    /// Passa a un'altra pagina conservando i tratti di quella attuale.
    fn show_page(&mut self, i: usize) {
        self.sync_doc_strokes();
        self.load_page(i);
    }

    /// Mostra la pagina `i` del documento (tratti salvati + sfondo), senza
    /// toccare la pagina precedente.
    fn load_page(&mut self, i: usize) {
        let (view, w, h) = {
            let s = self.hub.lock();
            let (w, h) = crate::scene::page_dims(&s.drawing);
            (s.view, w, h)
        };
        let Some(d) = &mut self.docui.doc else { return };
        let i = i.min(d.pages.len().saturating_sub(1));
        let Some(page) = d.pages.get(i) else { return };
        let strokes = page.strokes.clone();
        d.current = i;
        let bg = d.page_bg(i, view, w, h);
        self.hub.edit(|s| s.set_page(strokes, bg));
        self.board_zoom.fit();
        self.save_doc();
    }

    /// La chat propone firma e/o timbro in un posto del documento: compaiono in
    /// prova (prima il timbro, poi la firma sopra), uno alla volta; l'utente li
    /// applica con Invio o li salta con Esc.
    pub(super) fn sign_proposal(&mut self, p: crate::docagent::SignProposal) {
        use crate::signspot::{self, Kind as What};
        let Some(d) = &self.docui.doc else {
            self.status = "La chat ha proposto una firma, ma il documento è chiuso.".into();
            return;
        };
        if d.dir != p.dir {
            self.status =
                "La chat ha proposto una firma per un altro documento: riaprilo e richiedila."
                    .into();
            return;
        }
        let Some(page) = d.pages.get(p.spot.page) else {
            return;
        };
        let g = self.hub.lock().geom();
        let (dw, dh) = page.pdf.display_size();
        let page_rect = crate::document::fit_rect(dw, dh, g.w, g.h);
        let mut seal_rect = None;
        if p.sign && p.spot.kind != What::Firma {
            let Some(i) = p.stamp.filter(|&i| i < self.stampui.list.len()) else {
                self.status = "⚠ Il timbro proposto dalla chat non c'è più.".into();
                return;
            };
            let mut spec = self.stampui.list[i].spec.clone();
            spec.style = crate::stamp::jitter(&spec.style);
            let start = spec.style.clone();
            let r = signspot::place(
                &p.spot,
                page_rect,
                crate::stamp::natural_rect(&spec, &g, 0.5, 0.5),
                0.5,
            );
            seal_rect = Some(r);
            self.docui.proposed.push_back((
                p.spot.page,
                Stamp {
                    what: Placing::Seal {
                        spec,
                        saved: Some(i),
                        start,
                    },
                    rect: r,
                    drag: None,
                },
            ));
        }
        if p.sign && p.spot.kind != What::Timbro {
            let Some(sig) = self.docui.signature.clone() else {
                self.status = "Prima registra la firma («Registra firma»).".into();
                return;
            };
            let mut r = signspot::place(&p.spot, page_rect, sig.natural_rect(&g, 0.5, 0.5), 0.5);
            if let Some(sr) = seal_rect {
                r = signspot::over_stamp(sr, r, page_rect);
            }
            self.docui.proposed.push_back((
                p.spot.page,
                Stamp {
                    what: Placing::Sig(sig),
                    rect: r,
                    drag: None,
                },
            ));
        }
        if let Some(ds) = &p.date {
            // «data e luogo» con la città e l'inchiostro del timbro (o solo la data)
            let base = p
                .stamp
                .and_then(|i| self.stampui.list.get(i))
                .or(self.stampui.list.first())
                .map(|t| t.spec.clone())
                .unwrap_or_default();
            let mut spec = crate::stamp::date_place_today(&base);
            spec.style = crate::stamp::jitter(&spec.style);
            let start = spec.style.clone();
            let r = signspot::place(
                ds,
                page_rect,
                crate::stamp::natural_rect(&spec, &g, 0.5, 0.5),
                0.4,
            );
            self.docui.proposed.push_back((
                ds.page,
                Stamp {
                    what: Placing::Seal {
                        spec,
                        saved: None,
                        start,
                    },
                    rect: r,
                    drag: None,
                },
            ));
        }
        if self.docui.stamp.is_none() {
            self.next_proposed();
        }
    }

    /// Mette in prova la prossima firma o il prossimo timbro proposti dalla chat.
    fn next_proposed(&mut self) {
        let Some((page, st)) = self.docui.proposed.pop_front() else {
            return;
        };
        if self.docui.doc.as_ref().is_some_and(|d| d.current != page) {
            self.show_page(page);
        }
        let what = match &st.what {
            Placing::Sig(_) => "la firma",
            Placing::Seal { spec, .. } if spec.is_dated() => "data e luogo",
            Placing::Seal { .. } => "il timbro",
        };
        let more = match self.docui.proposed.len() {
            0 => String::new(),
            1 => " (poi ce n'è un'altra)".into(),
            n => format!(" (poi ce ne sono altre {n})"),
        };
        self.status = format!("La chat propone {what} qui: spostala se serve, Invio per applicarla, Esc per saltarla{more}.");
        self.docui.stamp = Some(st);
    }

    fn close_doc(&mut self) {
        self.save_doc();
        self.docui.doc = None;
        self.docui.stamp = None;
        self.docui.proposed.clear();
        self.docui.tex.clear();
        self.docui.renderer = None;
        self.docui.detail = None;
        self.docui.detail_want = None;
        let (stash, chart) = self.docui.board_stash.take().unwrap_or_default();
        self.hub.edit(|s| s.set_page(stash, chart));
        self.status = "Documento chiuso (resta in «Documenti recenti»).".into();
    }

    /// Ogni fotogramma: import finiti, file trascinati, salvataggio automatico,
    /// sfondo allineato a rotazione e misure del pad.
    pub(super) fn doc_tick(&mut self, ctx: &egui::Context) {
        while let Ok(r) = self.docui.import_rx.try_recv() {
            self.docui.importing = false;
            match r {
                Ok(d) => self.open_doc(d),
                Err(e) => self.status = format!("⚠ Import: {e}"),
            }
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if let Some(p) = dropped.into_iter().next() {
            self.start_import(p);
        }
        if self.docui.doc.is_some()
            && self.docui.capture.is_none()
            && self.hub.lock().rev != self.docui.saved_rev
            && self.docui.last_save.elapsed() > Duration::from_secs(4)
        {
            self.save_doc();
        }
        // Rotazione o misure del pad cambiate: ricalcola dove sta il documento.
        if let Some(d) = &self.docui.doc {
            let mut s = self.hub.lock();
            if let Some(bg) = &s.bg {
                let (w, h) = crate::scene::page_dims(&s.drawing);
                let g = PageGeom::new(s.view, w, h);
                if let Some(p) = d.pages.get(d.current) {
                    let (dw, dh) = p.pdf.display_size();
                    let r = document::fit_rect(dw, dh, g.w, g.h);
                    if r.iter()
                        .zip(bg.rect.iter())
                        .any(|(a, b)| (a - b).abs() > 1e-4)
                    {
                        if let Some(bg) = &mut s.bg {
                            bg.rect = r;
                        }
                        drop(s);
                        self.hub.edit(|_| {});
                    }
                }
            }
        }
    }

    /// Immagine della pagina del documento per lo schermo. Le evidenziature
    /// finite vengono fuse nell'immagine in "moltiplica" (come in un vero
    /// evidenziatore il testo sotto resta nero); quella in corso si disegna sopra.
    pub(super) fn page_image(&mut self, ctx: &egui::Context) -> Option<super::BgImage> {
        let (bg, hl, keep, dims, view) = {
            let s = self.hub.lock();
            let bg = s.bg.clone()?;
            let keep = s.active_index();
            let hl: Vec<Stroke> = s
                .drawing
                .strokes
                .iter()
                .enumerate()
                .filter(|(i, st)| st.highlight && Some(*i) != keep)
                .map(|(_, st)| st.clone())
                .collect();
            (bg, hl, keep, (s.drawing.width, s.drawing.height), s.view)
        };
        // la parte che si vede, nitida (WordCraft / PdfCraft): con questa le
        // evidenziature si disegnano sopra, trasparenti
        let detail = self.detail_tile(ctx, &bg);
        // un grafico dell'AI sulla lavagna: carta sotto, evidenziature sopra
        let chart = bg.is_chart();
        if hl.is_empty() || detail.is_some() || chart {
            let tex = self.bg_texture(ctx, &bg)?;
            return Some(super::BgImage {
                tex,
                paper: chart,
                rect: bg.rect,
                baked: false,
                keep: None,
                detail,
            });
        }
        // Firma delle evidenziature: se cambiano, si rifà l'immagine.
        let mut h: u64 = 1469598103934665603;
        for st in &hl {
            for v in [
                st.points.len() as u64,
                st.points[0].x.to_bits() as u64,
                st.points.last().unwrap().y.to_bits() as u64,
            ] {
                h = (h ^ v).wrapping_mul(1099511628211);
            }
        }
        let r = bg.rect;
        let key = format!("{}-hl{h:x}-{:.4}-{:.4}", bg.key, r[0], r[1]);
        // Immagini pronte dal thread.
        while let Ok((k, img)) = self.docui.comp_rx.try_recv() {
            let tex = ctx.load_texture(format!("doc-{k}"), img, page_tex_options());
            let prefix = format!("{}-hl", bg.key);
            self.docui.tex.retain(|old, _| !old.starts_with(&prefix));
            self.docui.tex.insert(k.clone(), tex);
            if self.docui.comp_pending.as_deref() == Some(k.as_str()) {
                self.docui.comp_pending = None;
            }
        }
        if let Some(t) = self.docui.tex.get(&key) {
            return Some(super::BgImage {
                tex: t.id(),
                paper: false,
                rect: [0.0, 0.0, 1.0, 1.0],
                baked: true,
                keep,
                detail: None,
            });
        }
        // Non ancora pronta: la prepara in un thread; intanto evidenziature
        // trasparenti disegnate sopra la pagina.
        if self.docui.comp_pending.as_deref() != Some(key.as_str()) {
            self.docui.comp_pending = Some(key.clone());
            let tx = self.docui.comp_tx.clone();
            let ctx2 = ctx.clone();
            let bg2 = bg.clone();
            std::thread::spawn(move || {
                let d = crate::stroke::Drawing {
                    strokes: hl,
                    width: dims.0,
                    height: dims.1,
                };
                let mut page = crate::scene::Page::from_drawing(&d, view);
                page.bg = Some(bg2);
                if let Ok((w, hgt, px)) = export::page_to_rgba(&page, 2200) {
                    let _ = tx.send((
                        key,
                        egui::ColorImage::from_rgba_premultiplied([w, hgt], &px),
                    ));
                    ctx2.request_repaint();
                }
            });
        }
        let tex = self.bg_texture(ctx, &bg)?;
        Some(super::BgImage {
            tex,
            paper: false,
            rect: bg.rect,
            baked: false,
            keep: None,
            detail: None,
        })
    }

    /// La parte visibile della pagina disegnata alla risoluzione dello
    /// schermo dal motore del documento (WordCraft per i Word, PdfCraft per i
    /// PDF): il testo resta nitido a ogni ingrandimento. Si ridisegna quando
    /// zoom e scorrimento si fermano; intanto resta quella di prima.
    /// Ritorna (immagine, zona della pagina del documento in frazioni).
    fn detail_tile(
        &mut self,
        ctx: &egui::Context,
        bg: &PageBg,
    ) -> Option<(egui::TextureId, [f32; 4], f32)> {
        let d = self.docui.doc.as_ref()?;
        let page = d.current;
        if bg.key != format!("{}-{}", d.id, page) {
            return None;
        }
        if self
            .docui
            .renderer
            .as_ref()
            .is_none_or(|(id, _)| *id != d.id)
        {
            let ctx2 = ctx.clone();
            let r =
                crate::docrender::Renderer::start(d.dir.clone(), d.original.clone(), move || {
                    ctx2.request_repaint()
                });
            self.docui.renderer = Some((d.id.clone(), r));
            self.docui.detail = None;
            self.docui.detail_pending = false;
        }
        let (_, renderer) = self.docui.renderer.as_ref()?;
        while let Some(r) = renderer.try_recv() {
            self.docui.detail_pending = false;
            match r {
                Ok(done) => {
                    let img = egui::ColorImage::from_rgba_premultiplied(done.size, &done.rgba);
                    let tex = ctx.load_texture(
                        format!("doc-detail-{}", done.key),
                        img,
                        egui::TextureOptions::LINEAR,
                    );
                    self.docui.detail =
                        Some((done.key, done.page, done.region, tex, Instant::now()));
                }
                Err(e) => tracing::warn!("pagina nitida: {e}"),
            }
        }
        // l'immagine nitida compare in 0,15 s sopra quella intera: niente scatto
        let shown = |det: &Option<(String, usize, [f32; 4], egui::TextureHandle, Instant)>| {
            det.as_ref().filter(|x| x.1 == page).map(|x| {
                let a = (x.4.elapsed().as_secs_f32() / 0.15).min(1.0);
                if a < 1.0 {
                    ctx.request_repaint();
                }
                (x.3.id(), x.2, a)
            })
        };
        // la pagina del documento sullo schermo e la parte che si vede
        let pad = self.docui.last_page;
        let doc_rect = egui::Rect::from_min_size(
            pad.min + egui::vec2(bg.rect[0] * pad.width(), bg.rect[1] * pad.height()),
            egui::vec2(bg.rect[2] * pad.width(), bg.rect[3] * pad.height()),
        );
        let ppp = ctx.pixels_per_point();
        // la zona visibile su pixel interi dello schermo: l'immagine nitida
        // ci cade sopra pixel per pixel, senza essere ricampionata
        let vis = doc_rect.intersect(self.docui.last_view);
        let snap = |v: f32| (v * ppp).round() / ppp;
        let vis = egui::Rect::from_min_max(
            egui::pos2(snap(vis.min.x), snap(vis.min.y)),
            egui::pos2(snap(vis.max.x), snap(vis.max.y)),
        )
        .intersect(doc_rect);
        if !vis.is_positive() || !doc_rect.is_positive() {
            return shown(&self.docui.detail);
        }
        let px = [
            (vis.width() * ppp).round().clamp(1.0, DETAIL_MAX) as u32,
            (vis.height() * ppp).round().clamp(1.0, DETAIL_MAX) as u32,
        ];
        let region = [
            (vis.min.x - doc_rect.min.x) / doc_rect.width(),
            (vis.min.y - doc_rect.min.y) / doc_rect.height(),
            vis.width() / doc_rect.width(),
            vis.height() / doc_rect.height(),
        ];
        let key = format!(
            "{}-{page}-{:.4}-{:.4}-{:.4}-{:.4}-{}x{}",
            d.id, region[0], region[1], region[2], region[3], px[0], px[1]
        );
        if self.docui.detail.as_ref().is_some_and(|x| x.0 == key) {
            return shown(&self.docui.detail);
        }
        let now = Instant::now();
        match &self.docui.detail_want {
            Some((k, since)) if *k == key => {
                if since.elapsed() >= Duration::from_millis(120) && !self.docui.detail_pending {
                    self.docui.detail_pending = true;
                    let page_pt = d
                        .pages
                        .get(page)
                        .map(|p| p.pdf.display_size())
                        .unwrap_or((595.0, 842.0));
                    renderer.request(crate::docrender::Request {
                        key,
                        page,
                        region,
                        px,
                        page_pt,
                    });
                } else {
                    ctx.request_repaint_after(Duration::from_millis(130));
                }
            }
            _ => {
                self.docui.detail_want = Some((key, now));
                ctx.request_repaint_after(Duration::from_millis(130));
            }
        }
        shown(&self.docui.detail)
    }

    /// Texture dello sfondo (in cache per pagina).
    pub(super) fn bg_texture(
        &mut self,
        ctx: &egui::Context,
        bg: &PageBg,
    ) -> Option<egui::TextureId> {
        if let Some(t) = self.docui.tex.get(&bg.key) {
            return Some(t.id());
        }
        // non tutte le pagine visitate restano in memoria (100 pagine ≈ 2,7 GB):
        // oltre una decina si tengono solo quelle di questa pagina
        if self.docui.tex.len() >= 10 {
            let k = bg.key.clone();
            self.docui.tex.retain(|key, _| key.starts_with(&k));
        }
        let pm = tiny_skia::Pixmap::decode_png(&bg.png).ok()?;
        let img = egui::ColorImage::from_rgba_premultiplied(
            [pm.width() as usize, pm.height() as usize],
            pm.data(),
        );
        let tex = ctx.load_texture(format!("doc-{}", bg.key), img, page_tex_options());
        let id = tex.id();
        self.docui.tex.insert(bg.key.clone(), tex);
        Some(id)
    }

    pub(super) fn apply_doc(&mut self, a: DocAction) {
        match a {
            DocAction::OpenDialog => {
                let picked = super::sysdlg::pick_file(
                    i18n::t("Apri un documento da firmare"),
                    i18n::t("Documenti"),
                    crate::docimport::EXTENSIONS,
                );
                if let Some(p) = picked {
                    self.start_import(p);
                }
            }
            DocAction::OpenRecent(id) => match Document::open_for(&id, self.doc_geom()) {
                Ok(d) => self.open_doc(d),
                Err(e) => self.status = format!("⚠ {e:#}"),
            },
            DocAction::Page(i) => self.show_page(i),
            DocAction::SaveSigned => {
                self.save_doc();
                let Some(d) = &self.docui.doc else { return };
                // stesso formato del documento: Word resta Word, PDF resta PDF;
                // dove salvarlo lo si sceglie (ultima cartella usata o exports/)
                let ext = d.signed_ext();
                let kind = match ext.as_str() {
                    "pdf" => "PDF",
                    "odt" => "Documento OpenDocument",
                    "rtf" => "Documento RTF",
                    "svg" | "svgz" => "Immagine SVG",
                    "png" => "Immagine PNG",
                    "jpg" | "jpeg" => "Immagine JPEG",
                    "webp" => "Immagine WebP",
                    "tif" | "tiff" => "Immagine TIFF",
                    _ => "Documento Word",
                };
                let title = format!("Salva il documento firmato ({kind})");
                let name = format!("{}-firmato", file_stem(&d.title));
                let Some(dst) =
                    super::savedlg::save_file(&mut self.settings, &title, &name, kind, &ext)
                else {
                    self.status =
                        "Salvataggio annullato: il documento e la firma restano qui.".into();
                    return;
                };
                let Some(d) = &self.docui.doc else { return };
                let id = d.id.clone();
                let (view, pad) = {
                    let s = self.hub.lock();
                    (s.view, s.drawing.clone())
                };
                // il documento (appena salvato) si riapre e si scrive in sottofondo:
                // un Word grande o una foto da 24 MP non bloccano la finestra
                self.status = "Salvo il documento firmato…".into();
                let tx = self.evt_tx.clone();
                std::thread::spawn(move || {
                    let r = crate::document::Document::open_for(
                        &id,
                        crate::document::geom_for(view, &pad),
                    )
                    .and_then(|d| d.export_signed(view, &pad, &dst));
                    let ev = match r {
                        Ok(()) => crate::actor::UiEvent::Exported {
                            written: vec![dst],
                            error: None,
                            doc: true,
                        },
                        Err(e) => crate::actor::UiEvent::Exported {
                            written: Vec::new(),
                            error: Some(format!("Salvataggio: {e:#}")),
                            doc: true,
                        },
                    };
                    let _ = tx.send(ev);
                });
            }
            DocAction::Print => {
                self.save_doc();
                let Some(d) = &self.docui.doc else { return };
                let (id, title) = (d.id.clone(), file_stem(&d.title));
                let (view, pad) = {
                    let s = self.hub.lock();
                    (s.view, s.drawing.clone())
                };
                self.print_job(title, move |dst| {
                    crate::document::Document::open_for(&id, crate::document::geom_for(view, &pad))?
                        .export_print(view, &pad, dst)
                });
            }
            DocAction::Trash(id) => {
                let title = crate::document::list()
                    .into_iter()
                    .find(|d| d.id == id)
                    .map(|d| d.title)
                    .unwrap_or_default();
                let msg = crate::i18n::tf(format!("Spostare «{title}» nel cestino dei documenti? Sparisce anche dal telefono collegato; si recupera dalla cartella documents/cestino."));
                if !super::sysdlg::confirm(crate::i18n::t("Sposta nel cestino"), &msg) {
                    return;
                }
                if self.docui.doc.as_ref().is_some_and(|d| d.id == id) {
                    self.close_doc();
                }
                self.docui.tabs.retain(|(t, _)| t != &id);
                self.status = match crate::document::trash(&id) {
                    Ok(()) => crate::i18n::tf(format!("«{title}» è nel cestino dei documenti.")),
                    Err(e) => format!("⚠ {e:#}"),
                };
            }
            DocAction::Close => {
                if let Some(id) = self.docui.doc.as_ref().map(|d| d.id.clone()) {
                    self.docui.tabs.retain(|(t, _)| t != &id);
                }
                self.close_doc();
            }
            DocAction::TabBoard => {
                if self.docui.doc.is_some() {
                    self.close_doc();
                    self.status =
                        "Lavagna. Il documento resta nella sua scheda: un clic per riaprirlo."
                            .into();
                }
            }
            DocAction::CloseTab(id) => {
                if self.docui.doc.as_ref().is_some_and(|d| d.id == id) {
                    self.close_doc();
                }
                self.docui.tabs.retain(|(t, _)| t != &id);
            }
            DocAction::StartCapture => {
                self.docui.stamp = None;
                if self.docui.capture.is_some() {
                    return;
                }
                self.sync_doc_strokes();
                let stash = {
                    let s = self.hub.lock();
                    (s.drawing.strokes.clone(), s.bg.clone())
                };
                self.docui.capture = Some(stash);
                self.hub.edit(|s| {
                    s.set_page(Vec::new(), None);
                    s.tool = crate::scene::Tool::Pen;
                });
                self.board_zoom.fit();
                self.status = "Firma sul pad, come su un foglio. Annulla (Cmd+Z) per riprovare, poi «Salva firma».".into();
            }
            DocAction::SaveCapture | DocAction::CancelCapture => {
                let save = matches!(a, DocAction::SaveCapture);
                let Some((strokes, bg)) = self.docui.capture.take() else {
                    return;
                };
                let (written, view) = {
                    let s = self.hub.lock();
                    (s.drawing.strokes.clone(), s.view)
                };
                self.hub.edit(|s| s.set_page(strokes, bg));
                if !save {
                    self.status = "Registrazione della firma annullata.".into();
                    return;
                }
                match Signature::from_strokes(&written, view).map(|mut sig| {
                    // registrandola di nuovo, colore e intensità restano quelli scelti
                    if let Some(old) = &self.docui.signature {
                        sig.intensity = old.intensity;
                        sig.color = old.color;
                    }
                    sig
                }) {
                    Some(sig) => match sig.save() {
                        Ok(()) => {
                            self.docui.signature = Some(sig);
                            self.status = "Firma registrata ✓".into();
                            // Con un documento aperto la si posa subito.
                            if self.docui.doc.is_some() {
                                self.apply_doc(DocAction::InsertSignature);
                            }
                        }
                        Err(e) => self.status = format!("⚠ firma: {e}"),
                    },
                    None => self.status = "Nessuna firma scritta: registrazione annullata.".into(),
                }
            }
            DocAction::InsertSignature => {
                let Some(sig) = self.docui.signature.clone() else {
                    self.status = "Prima registra la firma («Registra firma»).".into();
                    return;
                };
                let g = self.hub.lock().geom();
                let mut r = sig.natural_rect(&g, 0.68, 0.84);
                // mai più larga di metà pagina
                if r[2] > 0.5 {
                    let k = 0.5 / r[2];
                    r = sig.natural_rect(&g, 0.68, 0.84);
                    r = [
                        0.68 - r[2] * k / 2.0,
                        0.84 - r[3] * k / 2.0,
                        r[2] * k,
                        r[3] * k,
                    ];
                }
                self.docui.stamp = Some(Stamp {
                    what: Placing::Sig(sig),
                    rect: r,
                    drag: None,
                });
                self.status =
                    "Trascina la firma dove serve, rotella o angolo per la grandezza, poi Invio."
                        .into();
            }
            DocAction::ApplyStamp => {
                if let Some(st) = self.docui.stamp.take() {
                    let g = self.hub.lock().geom();
                    match st.what {
                        Placing::Sig(sig) => {
                            let strokes = sig.place(st.rect, &g);
                            self.hub.edit(|s| s.add_strokes(strokes));
                            self.status = "Firma apposta ✓ (Cmd+Z per toglierla).".into();
                        }
                        Placing::Seal { spec, saved, start } => {
                            // le regolazioni cambiate a mano restano per la prossima volta,
                            // le variazioni casuali no
                            if let Some(t) = saved.and_then(|i| self.stampui.list.get_mut(i)) {
                                let keep =
                                    crate::stamp::keep_edits(&t.spec.style, &start, &spec.style);
                                if keep != t.spec.style {
                                    t.spec.style = keep;
                                    let _ = self.stampui.save();
                                }
                            }
                            let stroke = Stroke::stamp(spec, crate::stamp::corners(st.rect, &g));
                            self.hub.edit(|s| s.add_strokes(vec![stroke]));
                            self.status = "Timbro apposto ✓ (Cmd+Z per toglierlo).".into();
                        }
                    }
                }
                // la prossima proposta della chat, se c'è
                self.next_proposed();
            }
            DocAction::PlaceSeal(i) => {
                let Some(t) = self.stampui.list.get(i) else {
                    return;
                };
                let mut spec = t.spec.clone();
                // ogni timbrata un po' diversa, come col tampone vero
                spec.style = crate::stamp::jitter(&spec.style);
                let start = spec.style.clone();
                let g = self.hub.lock().geom();
                let mut r = crate::stamp::natural_rect(&spec, &g, 0.3, 0.84);
                // mai più largo di metà pagina
                if r[2] > 0.5 {
                    let k = 0.5 / r[2];
                    r = [
                        0.3 - r[2] * k / 2.0,
                        0.84 - r[3] * k / 2.0,
                        r[2] * k,
                        r[3] * k,
                    ];
                }
                self.docui.stamp = Some(Stamp {
                    what: Placing::Seal {
                        spec,
                        saved: Some(i),
                        start,
                    },
                    rect: r,
                    drag: None,
                });
                self.status = "Trascina il timbro dove serve, rotella o angolo per la grandezza; regola colore, grana e inclinazione nella barra, poi Invio.".into();
            }
            DocAction::PlaceDate(i) => {
                let base = i
                    .and_then(|i| self.stampui.list.get(i))
                    .or(self.stampui.list.first())
                    .map(|t| t.spec.clone())
                    .unwrap_or_default();
                let mut spec = crate::stamp::date_place_today(&base);
                spec.style = crate::stamp::jitter(&spec.style);
                let start = spec.style.clone();
                let g = self.hub.lock().geom();
                let r = crate::stamp::natural_rect(&spec, &g, 0.3, 0.84);
                self.docui.stamp = Some(Stamp {
                    what: Placing::Seal {
                        spec,
                        saved: None,
                        start,
                    },
                    rect: r,
                    drag: None,
                });
                self.status = "Trascina data e luogo dove servono; il testo si cambia nella barra (Data e luogo), poi Invio.".into();
            }
            DocAction::Seal(e) => {
                let g = self.hub.lock().geom();
                if let Some(Stamp {
                    what: Placing::Seal { spec, .. },
                    rect,
                    ..
                }) = self.docui.stamp.as_mut()
                {
                    // stessa grandezza rispetto al timbro vero, stesso centro
                    let before = crate::stamp::natural_rect(spec, &g, 0.5, 0.5);
                    let k = rect[2] / before[2].max(1e-6);
                    let (cx, cy) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
                    e.apply(spec);
                    let n = crate::stamp::natural_rect(spec, &g, 0.5, 0.5);
                    let (w, h) = (n[2] * k, n[3] * k);
                    *rect = [cx - w / 2.0, cy - h / 2.0, w, h];
                }
            }
            DocAction::SigLook { color, intensity } => {
                if let Some(Stamp {
                    what: Placing::Sig(sig),
                    ..
                }) = self.docui.stamp.as_mut()
                {
                    if let Some(c) = color {
                        sig.color = c;
                    }
                    if let Some(v) = intensity {
                        sig.intensity = v.clamp(crate::signature::MIN_INTENSITY, 1.0);
                    }
                    // resta per la prossima volta (e va al telefono con la sincronizzazione)
                    let _ = sig.save();
                    self.docui.signature = Some(sig.clone());
                }
            }
            DocAction::StampWindow(sel) => self.open_stamp_window(sel),
            DocAction::CancelStamp => {
                self.docui.stamp = None;
                self.next_proposed();
            }
            DocAction::OpenLastExport => {
                if let Some(p) = &self.docui.last_export {
                    crate::platform::open(p);
                }
            }
            DocAction::SignedInfo => self.docui.signed_info = !self.docui.signed_info,
            DocAction::ExtractSigned => {
                let Some(d) = self.docui.doc.as_ref().filter(|d| d.signed.is_some()) else {
                    return;
                };
                let ext = d.signed_source_ext();
                let kind = match ext.as_str() {
                    "pdf" => "PDF",
                    "docx" | "doc" => "Documento Word",
                    "odt" => "Documento OpenDocument",
                    "rtf" => "RTF",
                    "png" | "jpg" | "jpeg" | "webp" | "tif" | "tiff" | "bmp" | "gif" => "Immagine",
                    _ => "Documento",
                };
                let stem = super::file_stem(&d.title);
                let Some(dst) = super::savedlg::save_file(
                    &mut self.settings,
                    "Estrai il documento firmato (senza busta)",
                    &stem,
                    kind,
                    &ext,
                ) else {
                    return;
                };
                match d
                    .signed_source()
                    .ok_or_else(|| "documento senza originale".to_string())
                    .and_then(|src| std::fs::copy(&src, &dst).map_err(|e| e.to_string()))
                {
                    Ok(_) => {
                        self.status =
                            format!("{} {}", i18n::t("Documento estratto:"), dst.display())
                    }
                    Err(e) => self.status = format!("⚠ {e}"),
                }
            }
        }
    }

    /// La finestra «Firma digitale del documento»: chi ha firmato il `.p7m` da
    /// cui è venuto, quando, e se la firma è ancora integra.
    pub(super) fn signed_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        use super::theme::{icon, semibold, Tokens};
        if !self.docui.signed_info {
            return;
        }
        let Some(d) = self.docui.doc.as_ref().filter(|d| d.signed.is_some()) else {
            return;
        };
        let s = d.signed.clone().unwrap();
        let t = Tokens::get(ctx);
        let mut open = true;
        let mut act = None;
        let mut close = false;
        egui::Window::new(i18n::t("Firma digitale del documento"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                let (good, bad) = (egui::Color32::from_rgb(40, 140, 70), egui::Color32::from_rgb(200, 40, 40));
                let (glyph, verdict, color) = if s.intact {
                    (ic::SEAL_CHECK, i18n::t("Firma integra: il documento non è cambiato dopo la firma"), good)
                } else {
                    (ic::WARNING_CIRCLE, i18n::t("La firma non corrisponde al documento: è stato cambiato dopo la firma"), bad)
                };
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(glyph).font(icon(24.0)).color(color));
                    ui.label(egui::RichText::new(verdict).font(semibold(13.0)).color(color));
                });
                ui.add_space(8.0);
                egui::Grid::new("signed_grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    let dim = |s: &str| egui::RichText::new(s.to_string()).color(t.text_dim);
                    ui.label(dim(i18n::t("Firmatario")));
                    ui.label(&s.signer);
                    ui.end_row();
                    ui.label(dim(i18n::t("Emesso da")));
                    ui.label(&s.issuer);
                    ui.end_row();
                    ui.label(dim(i18n::t("Data della firma")));
                    ui.label(s.when.as_deref().unwrap_or(i18n::t("non indicata")));
                    ui.end_row();
                    ui.label(dim(i18n::t("Certificato")));
                    let v = match s.valid_at_signing {
                        Some(true) => i18n::t("valido alla data della firma"),
                        Some(false) => i18n::t("non valido alla data della firma"),
                        None => i18n::t("validità non controllata (senza data di firma)"),
                    };
                    ui.label(if s.validity.is_empty() { v.to_string() } else { format!("{v} ({})", s.validity) });
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.add(egui::Label::new(egui::RichText::new(i18n::t("La catena di certificati non si verifica qui: per la validità legale della firma usa un verificatore riconosciuto (per esempio quello della Gazzetta Ufficiale, o Aruba Sign, Dike…).")).font(super::theme::regular(11.5)).color(t.text_dim)).wrap());
                for n in &s.notes {
                    ui.add(egui::Label::new(egui::RichText::new(n).font(super::theme::regular(11.5)).color(t.text_dim)).wrap());
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(egui::RichText::new(format!("{} {}", ic::FILE_ARROW_DOWN, i18n::t("Estrai il documento…"))).font(super::theme::regular(12.5))).clicked() {
                        act = Some(DocAction::ExtractSigned);
                    }
                    if ui.button(egui::RichText::new(i18n::t("Chiudi")).font(super::theme::regular(12.5))).clicked() {
                        close = true;
                    }
                });
            });
        self.docui.signed_info = open && !close;
        if let Some(a) = act {
            actions.push(Action::Doc(a));
        }
    }

    /// Schede dei file: «Lavagna» e i documenti aperti, con ✕ per chiuderli.
    /// A destra le pagine del documento aperto.
    pub(super) fn file_tabs(&self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        use super::theme::{icon, medium, semibold, Tokens};
        use egui::{pos2, vec2, Align2, Sense};
        let t = Tokens::get(ui.ctx());
        let active = self.docui.doc.as_ref().map(|d| d.id.clone());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            // una scheda: Some(true) = clic, Some(false) = chiudi; trascinandola
            // sulla chat AI il foglio o il documento vanno nel contesto della chat
            let tab = |ui: &mut egui::Ui, on: bool, glyph: &str, text: &str, closable: bool, drag: ChatDrag| -> Option<bool> {
                let text = i18n::tr(text);
                let text: &str = &text;
                let font = if on { semibold(12.0) } else { medium(12.0) };
                let tw = ui.painter().layout_no_wrap(text.to_string(), font.clone(), t.text).size().x;
                let w = tw + 40.0 + if closable { 20.0 } else { 0.0 };
                let (r, resp) = ui.allocate_exact_size(vec2(w, 27.0), Sense::click_and_drag());
                resp.dnd_set_drag_payload(drag);
                let resp = resp.on_hover_text(i18n::t("Clic per aprire · trascina sulla chat AI per allegarlo"));
                let round = egui::CornerRadius { nw: 6, ne: 6, sw: 0, se: 0 };
                if on {
                    ui.painter().rect_filled(r, round, t.input);
                    ui.painter().rect_filled(egui::Rect::from_min_size(r.min + vec2(6.0, 0.0), vec2(r.width() - 12.0, 2.5)), 1.0, t.accent);
                } else if resp.hovered() {
                    ui.painter().rect_filled(r, round, t.hover);
                }
                let col = if on { t.text } else { t.text_dim };
                ui.painter().text(pos2(r.min.x + 16.0, r.center().y), Align2::CENTER_CENTER, glyph, icon(14.0), if on { t.accent_text } else { t.text_dim });
                ui.painter().text(pos2(r.min.x + 28.0, r.center().y), Align2::LEFT_CENTER, i18n::tr(text).into_owned(), font, col);
                let mut out = None;
                if closable {
                    let x = egui::Rect::from_center_size(pos2(r.max.x - 14.0, r.center().y), vec2(18.0, 18.0));
                    let xr = ui.interact(x, resp.id.with("close"), Sense::click());
                    if xr.hovered() {
                        ui.painter().rect_filled(x, 4.0, t.pressed);
                    }
                    ui.painter().text(x.center(), Align2::CENTER_CENTER, ic::X, icon(12.0), col);
                    if xr.on_hover_text(i18n::t("Chiudi questo file")).clicked() {
                        out = Some(false);
                    }
                }
                if out.is_none() && resp.clicked() {
                    out = Some(true);
                }
                out
            };
            let board = self.center == super::workspace::Center::Board;
            if tab(ui, board && active.is_none(), ic::CHALKBOARD_SIMPLE, "Lavagna", false, ChatDrag::Board) == Some(true) {
                actions.push(Action::ShowBoard);
                actions.push(doc(DocAction::TabBoard));
            }
            for (id, title) in &self.docui.tabs {
                let on = board && active.as_deref() == Some(id.as_str());
                let short: String = if title.chars().count() > 32 { format!("{}…", title.chars().take(31).collect::<String>()) } else { title.clone() };
                match tab(ui, on, ic::FILE_TEXT, &short, true, ChatDrag::Doc(id.clone(), title.clone())) {
                    Some(false) => actions.push(doc(DocAction::CloseTab(id.clone()))),
                    Some(true) if !on => {
                        actions.push(Action::ShowBoard);
                        if active.as_deref() != Some(id.as_str()) {
                            actions.push(doc(DocAction::OpenRecent(id.clone())));
                        }
                    }
                    _ => {}
                }
            }
            self.web_tabs(ui, actions);
            if self.docui.importing {
                ui.spinner();
            } else if super::widgets::icon_button(ui, ic::PLUS, "Apri un documento (Cmd+O)", vec2(24.0, 24.0), true).clicked() {
                actions.push(doc(DocAction::OpenDialog));
            }
            if let Some(d) = self.docui.doc.as_ref().filter(|_| board) {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let n = d.pages.len();
                    if let Some(s) = &d.signed {
                        // il documento è venuto da un .p7m: chi l'ha firmato, un clic
                        let tip = format!("{} {}", i18n::t("Documento firmato digitalmente: chi, quando e se la firma è integra"), s.signer);
                        if super::widgets::icon_button(ui, ic::SEAL_CHECK, &tip, vec2(24.0, 22.0), true).clicked() {
                            actions.push(doc(DocAction::SignedInfo));
                        }
                    }
                    if super::widgets::icon_button(ui, ic::CARET_DOWN, "Pagina successiva (PagGiù)", vec2(24.0, 22.0), d.current + 1 < n).clicked() {
                        actions.push(doc(DocAction::Page(d.current + 1)));
                    }
                    ui.label(egui::RichText::new(i18n::tf(format!("pagina {} di {n}", d.current + 1))).font(super::theme::regular(11.5)).color(t.text_dim));
                    if super::widgets::icon_button(ui, ic::CARET_UP, "Pagina precedente (PagSu)", vec2(24.0, 22.0), d.current > 0).clicked() {
                        actions.push(doc(DocAction::Page(d.current - 1)));
                    }
                });
            }
        });
    }

    pub(super) fn doc_keys(&self, ctx: &egui::Context, actions: &mut Vec<Action>) -> bool {
        if ctx.egui_wants_keyboard_input() {
            return false;
        }
        ctx.input(|i| {
            if self.docui.stamp.is_some() {
                if i.key_pressed(egui::Key::Enter) {
                    actions.push(doc(DocAction::ApplyStamp));
                    return true;
                }
                if i.key_pressed(egui::Key::Escape) {
                    actions.push(doc(DocAction::CancelStamp));
                    return true;
                }
            }
            if let Some(d) = &self.docui.doc {
                if i.key_pressed(egui::Key::PageDown) && d.current + 1 < d.pages.len() {
                    actions.push(doc(DocAction::Page(d.current + 1)));
                    return true;
                }
                if i.key_pressed(egui::Key::PageUp) && d.current > 0 {
                    actions.push(doc(DocAction::Page(d.current - 1)));
                    return true;
                }
            }
            false
        })
    }

    fn stamp_screen_rect(&self, st: &Stamp) -> egui::Rect {
        let p = self.docui.last_page;
        egui::Rect::from_min_size(
            p.min + egui::vec2(st.rect[0] * p.width(), st.rect[1] * p.height()),
            egui::vec2(st.rect[2] * p.width(), st.rect[3] * p.height()),
        )
    }

    /// Mouse sulla firma da posizionare. Ritorna true se l'input è suo (allora
    /// la pagina non si sposta né si ingrandisce).
    pub(super) fn stamp_input(&mut self, ui: &egui::Ui, resp: &egui::Response) -> bool {
        let page = self.docui.last_page;
        let Some(st) = self.docui.stamp.as_ref() else {
            return false;
        };
        if !page.is_positive() {
            return false;
        }
        let srect = self.stamp_screen_rect(st);
        let handle = egui::Rect::from_center_size(srect.max, egui::vec2(22.0, 22.0));
        let st = self.docui.stamp.as_mut().unwrap();
        if resp.drag_started() {
            // dove è stato premuto il tasto (non dove si trova ora il puntatore)
            let origin = ui
                .input(|i| i.pointer.press_origin())
                .or(resp.interact_pointer_pos());
            st.drag = origin.and_then(|p| {
                if handle.contains(p) {
                    Some(Drag::Resize)
                } else if srect.expand(6.0).contains(p) {
                    Some(Drag::Move)
                } else {
                    None
                }
            });
        }
        if resp.drag_stopped() {
            st.drag = None;
        }
        if let (Some(mode), true) = (st.drag, resp.dragged()) {
            let d = resp.drag_delta();
            match mode {
                Drag::Move => {
                    st.rect[0] += d.x / page.width();
                    st.rect[1] += d.y / page.height();
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
                Drag::Resize => {
                    let w_px = st.rect[2] * page.width();
                    let k = ((w_px + d.x) / w_px).max(0.05);
                    if w_px * k > 20.0 {
                        st.rect[2] *= k;
                        st.rect[3] *= k;
                    }
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                }
            }
            return true;
        }
        let Some(hover) = resp.hover_pos() else {
            return st.drag.is_some();
        };
        if !(srect.expand(6.0).contains(hover) || handle.contains(hover)) {
            return st.drag.is_some();
        }
        ui.ctx().set_cursor_icon(if handle.contains(hover) {
            egui::CursorIcon::ResizeNwSe
        } else {
            egui::CursorIcon::Grab
        });
        // rotella / pizzico sulla firma: grandezza attorno al centro
        let mut k = 1.0_f32;
        for e in ui.input(|i| i.events.clone()) {
            match e {
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta,
                    ..
                } => k *= 1.1_f32.powf(delta.y),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta,
                    ..
                } => k *= (delta.y / 300.0).exp(),
                egui::Event::Zoom(f) => k *= f,
                _ => {}
            }
        }
        if (k - 1.0).abs() > 1e-4 {
            let (cx, cy) = (st.rect[0] + st.rect[2] / 2.0, st.rect[1] + st.rect[3] / 2.0);
            let (w, h) = (st.rect[2] * k, st.rect[3] * k);
            if w * page.width() > 20.0 && w < 1.5 {
                st.rect = [cx - w / 2.0, cy - h / 2.0, w, h];
            }
        }
        true
    }

    /// La firma da posizionare, tratto per tratto.
    pub(super) fn ribbon_sig(&self, ui: &mut egui::Ui, sig: &Signature, actions: &mut Vec<Action>) {
        use super::widgets::group;
        let look = |color, intensity| Action::Doc(DocAction::SigLook { color, intensity });
        group(ui, "Inchiostro", |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                let swatch = |ui: &mut egui::Ui, c: egui::Color32, on: bool| {
                    let (r, resp) =
                        ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
                    ui.painter().circle_filled(r.center(), 7.0, c);
                    if on {
                        ui.painter().circle_stroke(
                            r.center(),
                            8.5,
                            egui::Stroke::new(2.0, ui.visuals().strong_text_color()),
                        );
                    }
                    resp
                };
                for row in crate::signature::INKS.chunks(7) {
                    ui.horizontal(|ui| {
                        for (name, c) in row {
                            if swatch(
                                ui,
                                egui::Color32::from_rgb(c[0], c[1], c[2]),
                                sig.color == Some(*c),
                            )
                            .on_hover_text(crate::i18n::t(name))
                            .clicked()
                            {
                                actions.push(look(Some(Some(*c)), None));
                            }
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(
                            sig.color.is_none(),
                            egui::RichText::new(crate::i18n::t("Come l'hai scritta")).size(11.0),
                        )
                        .clicked()
                    {
                        actions.push(look(Some(None), None));
                    }
                    ui.spacing_mut().slider_width = 90.0;
                    ui.label(egui::RichText::new(crate::i18n::t("Intensità")).size(11.0));
                    let mut x = sig.intensity * 100.0;
                    if ui
                        .add(
                            egui::Slider::new(
                                &mut x,
                                crate::signature::MIN_INTENSITY * 100.0..=100.0,
                            )
                            .suffix(" %")
                            .fixed_decimals(0),
                        )
                        .on_hover_text(crate::i18n::t(
                            "Più bassa, tratto più chiaro e sottile, come una penna che scarica",
                        ))
                        .changed()
                    {
                        actions.push(look(None, Some(x / 100.0)));
                    }
                });
            });
        });
    }

    fn paint_sig(
        &self,
        painter: &egui::Painter,
        page: egui::Rect,
        r: egui::Rect,
        sig: &Signature,
        st: &Stamp,
        g: &PageGeom,
    ) {
        let scale = st.rect[3] / (sig.h / g.h);
        for s in &sig.inked() {
            let col = egui::Color32::from_rgb(s.color[0], s.color[1], s.color[2]);
            let w = (s.width * scale * page.height() / 800.0).max(0.8);
            let pts: Vec<egui::Pos2> = s
                .points
                .iter()
                .map(|p| {
                    egui::pos2(
                        r.left() + p.x / sig.w * r.width(),
                        r.top() + p.y / sig.h * r.height(),
                    )
                })
                .collect();
            if pts.len() == 1 {
                painter.circle_filled(pts[0], w * 0.6, col);
            } else {
                painter.add(egui::Shape::line(pts, egui::Stroke::new(w, col)));
            }
        }
    }

    /// Disegna sopra la pagina: firma da posizionare, avviso di registrazione.
    pub(super) fn paint_doc_overlay(
        &self,
        painter: &egui::Painter,
        page: egui::Rect,
        scene: &Scene,
    ) {
        if let Some(st) = &self.docui.stamp {
            let r = self.stamp_screen_rect(st);
            let g = scene.geom();
            match &st.what {
                Placing::Seal { spec, .. } => {
                    let uv = [
                        st.rect[0],
                        st.rect[1],
                        st.rect[0] + st.rect[2],
                        st.rect[1] + st.rect[3],
                    ];
                    super::timbro_ui::paint_placed(painter, page, spec, uv, 0);
                }
                Placing::Sig(sig) => self.paint_sig(painter, page, r, sig, st, &g),
            }
            let accent = egui::Color32::from_rgb(40, 110, 220);
            let b = r.expand(6.0);
            for (a, c) in [
                (b.left_top(), b.right_top()),
                (b.right_top(), b.right_bottom()),
                (b.right_bottom(), b.left_bottom()),
                (b.left_bottom(), b.left_top()),
            ] {
                painter.add(egui::Shape::dashed_line(
                    &[a, c],
                    egui::Stroke::new(1.5_f32, accent),
                    6.0,
                    4.0,
                ));
            }
            painter.rect_filled(
                egui::Rect::from_center_size(r.max, egui::vec2(12.0, 12.0)),
                2.0,
                accent,
            );
        }
        if self.docui.capture.is_some() {
            let text = format!("{} FIRMA SUL PAD", ic::SIGNATURE);
            let galley = painter.layout_no_wrap(
                i18n::tf(text),
                egui::FontId::proportional(20.0),
                egui::Color32::WHITE,
            );
            let pos = egui::pos2(page.center().x - galley.size().x / 2.0, page.top() + 16.0);
            let r = egui::Rect::from_min_size(pos, galley.size()).expand2(egui::vec2(12.0, 6.0));
            painter.rect_filled(r, 6.0, egui::Color32::from_rgb(40, 110, 220));
            painter.galley(pos, galley, egui::Color32::WHITE);
        }
    }
}
