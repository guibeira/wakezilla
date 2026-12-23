//! The page that a client serves on its own computer. It never calls the dashboard's `/api`.

use super::{
    keep_awake::KeepAwakePanel,
    widgets::{Icon, Topbar},
};
use crate::api::KeepAwakeSource;
use leptos::prelude::*;

#[component]
pub fn LocalPage() -> impl IntoView {
    let view = RwSignal::new(None);
    let hostname = Memo::new(move |_| {
        view.with(|view: &Option<wakezilla_common::KeepAwakeView>| {
            view.as_ref()
                .map_or("This computer".to_owned(), |view| view.hostname.clone())
        })
    });
    let address = window().location().host().unwrap_or_default();
    view! {
        <div class="landscape" aria-hidden="true"></div>
        <div class="app-shell dashboard-v2">
            <Topbar home="/local" />
            <main class="local-page">
                <header class="machine-page-header">
                    <span class="machine-glyph large online">
                        <Icon name="server" />
                    </span>
                    <div>
                        <h1>{hostname}</h1>
                        <p>{format!("Keep awake settings for this computer · {address}")}</p>
                    </div>
                </header>
                <KeepAwakePanel source=KeepAwakeSource::Local view machine=hostname.into() />
            </main>
            <footer class="footer">
                <span>"Wakezilla · your services, within reach."</span>
            </footer>
        </div>
    }
}
