use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen(inline_js = r#"
export async function copy_command(value) {
    if (navigator.clipboard && window.isSecureContext) {
        try { await navigator.clipboard.writeText(value); return; } catch {}
    }
    const textarea = document.createElement('textarea');
    textarea.value = value;
    textarea.setAttribute('readonly', '');
    textarea.style.cssText = 'position:fixed;top:0;left:0;width:1px;height:1px;opacity:0';
    const active = document.activeElement;
    (document.querySelector('dialog[open]') || document.body).appendChild(textarea);
    try {
        textarea.select();
        textarea.setSelectionRange(0, value.length);
        if (!document.execCommand('copy')) throw new Error('copy failed');
    } finally { textarea.remove(); if (active?.isConnected) active.focus({preventScroll:true}); }
}
export function apply_theme(light) {
    document.documentElement.dataset.theme = light ? 'light' : 'dark';
    document.querySelector('meta[name="theme-color"]').content = light ? '#edf2e9' : '#1c292b';
    try { localStorage.setItem('wakezilla-theme', light ? 'light' : 'dark'); } catch {}
}
export function initial_theme() { return document.documentElement.dataset.theme === 'light'; }
export function focus_dialog() {
    const dialog = document.querySelector('dialog[open]');
    if (!dialog) return;
    dialog.scrollTop = 0;
    dialog.querySelector('#modal-title')?.focus({preventScroll:true});
}
export function focus_machine_tab() {
    requestAnimationFrame(() => document.querySelector('.machine-page-tabs [aria-selected="true"]')?.focus());
}
export async function prepare_service_icon(file, maxBytes, size) {
    if (!file.size || file.size > maxBytes) throw new Error('Choose an image up to 2 MB.');
    const source = URL.createObjectURL(file);
    try {
        const image = new Image();
        image.src = source;
        try { await image.decode(); } catch { throw new Error('Choose a valid image.'); }
        const largest = Math.max(image.naturalWidth, image.naturalHeight);
        if (!largest || largest > 8192) throw new Error('Choose an image up to 8192 pixels wide and high.');
        const scale = Math.min(1, size / largest);
        const canvas = document.createElement('canvas');
        canvas.width = Math.max(1, Math.round(image.naturalWidth * scale));
        canvas.height = Math.max(1, Math.round(image.naturalHeight * scale));
        try {
            canvas.getContext('2d').drawImage(image, 0, 0, canvas.width, canvas.height);
            const preview = canvas.toDataURL('image/png');
            const bytes = Uint8Array.from(atob(preview.split(',')[1]), value => value.charCodeAt(0));
            return { preview, bytes };
        } catch { throw new Error('Could not prepare this image. Choose another file.'); }
    } finally { URL.revokeObjectURL(source); }
}
"#)]
extern "C" {
    fn copy_command(value: &str) -> js_sys::Promise;
    pub fn apply_theme(light: bool);
    pub fn initial_theme() -> bool;
    pub fn focus_dialog();
    pub fn focus_machine_tab();
    fn prepare_service_icon(file: &web_sys::File, max_bytes: usize, size: u32) -> js_sys::Promise;
}

#[derive(Clone)]
pub struct PreparedServiceIcon {
    pub preview: String,
    pub bytes: Vec<u8>,
    pub filename: String,
}

pub async fn prepare_icon(file: &web_sys::File) -> Result<PreparedServiceIcon, String> {
    let result = JsFuture::from(prepare_service_icon(
        file,
        wakezilla_common::MAX_SERVICE_ICON_FILE_BYTES,
        wakezilla_common::SERVICE_ICON_SIZE,
    ))
    .await
    .map_err(|error| {
        js_sys::Reflect::get(&error, &"message".into())
            .ok()
            .and_then(|message| message.as_string())
            .unwrap_or_else(|| "Could not read this image. Choose another file.".into())
    })?;
    let preview = js_sys::Reflect::get(&result, &"preview".into())
        .ok()
        .and_then(|value| value.as_string())
        .ok_or_else(|| "Could not prepare the service icon.".to_owned())?;
    let bytes = js_sys::Reflect::get(&result, &"bytes".into())
        .map_err(|_| "Could not prepare the service icon.".to_owned())?;
    Ok(PreparedServiceIcon {
        preview,
        bytes: js_sys::Uint8Array::new(&bytes).to_vec(),
        filename: file.name(),
    })
}

pub async fn copy(value: &str) -> Result<(), String> {
    JsFuture::from(copy_command(value))
        .await
        .map(|_| ())
        .map_err(|_| "Could not copy. Select the command and copy it manually.".to_owned())
}
