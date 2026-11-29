use super::{
    catalog::{MachineGlyph, ServiceCatalog},
    history::HistoryPanel,
    machine::MachineDialog,
    state::{DashboardRoute, DashboardState, DialogView, MachineStatus},
    widgets::Icon,
};
use crate::models::Machine;
use leptos::prelude::*;

#[component]
pub fn MachinePage(state: DashboardState, mac: String, tab: String) -> impl IntoView {
    let route_mac = StoredValue::new(mac);
    let tab = StoredValue::new(tab);
    let current = Memo::new(move |_| {
        state.machines.with(|ms| {
            ms.iter()
                .find(|m| m.mac.eq_ignore_ascii_case(&route_mac.get_value()))
                .cloned()
        })
    });
    view! {<Show when=move||current.get().is_some() fallback=move||view!{<div class="glass empty-state"><h1>"Machine not found"</h1><p>"It may have been removed from the dashboard."</p><button class="button" on:click=move|_|state.go(DashboardRoute::Machines)>"All machines"</button></div>}>
            {move||current.get_untracked().map(|machine|{
                let mac=StoredValue::new(machine.mac.clone());
                let machine=StoredValue::new(machine);
                view!{<section class="machine-dashboard"><nav class="breadcrumbs" aria-label="Breadcrumb"><button on:click=move|_|state.go(DashboardRoute::Machines)><Icon name="arrow"/>"Machines"</button><Icon name="chevron"/><span>{move||current.get().map(|m|m.name).unwrap_or_default()}</span></nav>
                    <header class="machine-page-header"><MachineGlyph state mac=machine.get_value().mac large=true/><div><h1>{move||current.get().map(|m|m.name).unwrap_or_default()}</h1><p>{move||current.get().map(|m|format!("{} · {}",super::widgets::MACHINE_TYPES.iter().find(|(t,_,_)|*t==m.machine_type).map(|(_,_,l)|*l).unwrap_or("Machine"),m.ip)).unwrap_or_default()}</p></div>
                        <button class="button machine-power" disabled=move||state.pending.with(|p|p.contains_key(&mac.get_value())) on:click=move|_|{if let Some(machine)=current.get_untracked(){if state.status(&machine.mac)==MachineStatus::Online{if machine.can_be_turned_off{state.dialog.set(Some(DialogView::Shutdown {machine:Box::new(machine)}));}else{state.go(DashboardRoute::Machine{mac:machine.mac,tab:"settings".into()});}}else{state.power(machine,true);}}}><Icon name="power"/>{move||if state.pending.with(|p|p.contains_key(&mac.get_value())){"Please wait..."}else if state.status(&mac.get_value())==MachineStatus::Online{if current.get().is_some_and(|m|m.can_be_turned_off){"Shut down"}else{"Set up client"}}else{"Wake machine"}}</button>
                    </header>
                    <nav class="machine-page-tabs" aria-label="Machine sections" on:keydown=move|e:web_sys::KeyboardEvent|{
        let tabs=["services","activity","settings"];let position=tabs.iter().position(|t|*t==tab.get_value()).unwrap_or(0);
        let next=match e.key().as_str(){"ArrowRight"=>(position+1)%3,"ArrowLeft"=>(position+2)%3,"Home"=>0,"End"=>2,_=>return};
        e.prevent_default();state.go(DashboardRoute::Machine{mac:mac.get_value(),tab:tabs[next].into()});super::browser::focus_machine_tab();
    }>{[("services","Services","grid"),("activity","Activity","activity"),("settings","Settings","sliders")].into_iter().map(move|(value,label,icon)|view!{<a href=DashboardRoute::Machine{mac:mac.get_value(),tab:value.into()}.path() class:active=tab.get_value()==value aria-current=if tab.get_value()==value{Some("page")}else{None} on:click=move|event:web_sys::MouseEvent|{if event.button()==0&&!event.ctrl_key()&&!event.meta_key()&&!event.shift_key()&&!event.alt_key(){event.prevent_default();state.go(DashboardRoute::Machine{mac:mac.get_value(),tab:value.into()});}}><Icon name=icon/>{label}</a>}).collect_view()}</nav>
                    {match tab.get_value().as_str(){
                        "activity"=>view!{<section class="machine-activity"><div class="section-heading"><div><h1>"Machine activity"</h1><p>"Visits to services saved on this machine."</p></div></div><HistoryPanel mac=mac.get_value() show_back=false on_back=Callback::new(move|()|state.go(DashboardRoute::Machine {mac:mac.get_value(),tab:"services".into()}))/></section>}.into_any(),
                        "settings"=>view!{<section class="machine-settings"><div class="section-heading"><div><h1>"Machine settings"</h1><p>"Edit the machine details and preferences."</p></div></div><MachineDialog state initial=machine.get_value() creating=false embedded=true/></section>}.into_any(),
                        _=>view!{<ServiceCatalog state mac=mac.get_value()/>}.into_any(),
                    }}
                </section>}
            })}
        </Show>}
}

#[component]
pub fn MachineList(state: DashboardState) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let filter = RwSignal::new("all");
    let count = move |status| {
        state
            .machines
            .with(|ms| ms.iter().filter(|m| state.status(&m.mac) == status).count())
    };
    let visible = Memo::new(move |_| {
        let q = query.get().trim().to_lowercase();
        state
            .machines
            .get()
            .into_iter()
            .filter(|m| {
                let matches = match filter.get() {
                    "online" => state.status(&m.mac) == MachineStatus::Online,
                    "unreachable" => state.status(&m.mac) == MachineStatus::Unreachable,
                    _ => true,
                };
                matches
                    && (q.is_empty() || format!("{} {}", m.name, m.ip).to_lowercase().contains(&q))
            })
            .collect::<Vec<_>>()
    });
    view! {<section class="all-machines"><div class="section-heading"><div><h1>"All machines"</h1><p>"Your machines and their connection status."</p></div><button class="button button-primary" on:click=move|_|state.add_machine()><Icon name="plus"/>"Add machine"</button></div>
        <div class="machine-statistics"><div class="glass"><span>"Total machines"</span><strong>{move||state.machines.get().len()}</strong></div><div class="glass"><span>"Online"</span><strong>{move||count(MachineStatus::Online)}</strong></div><div class="glass"><span>"Unreachable"</span><strong>{move||count(MachineStatus::Unreachable)}</strong></div></div>
        <div class="catalog-toolbar"><label class="search-field"><Icon name="search"/><input aria-label="Filter machines" placeholder="Filter by machine or IP" type="search" prop:value=move||query.get() on:input=move|e|query.set(event_target_value(&e))/></label><select aria-label="Machine status" prop:value=move||filter.get() on:change=move|e|filter.set(match event_target_value(&e).as_str(){"online"=>"online","unreachable"=>"unreachable",_=>"all"})><option value="all">"All statuses"</option><option value="online">"Online"</option><option value="unreachable">"Unreachable"</option></select></div>
        <div class="machine-list-scroll"><div class="machine-grid"><For each=move||visible.get() key=|m|format!("{}-{}-{}-{}",m.mac,m.name,m.ip,m.port_forwards.len()) children=move|m|view!{<MachineSummary state machine=m/>}/></div><Show when=move||visible.get().is_empty()><div class="glass empty-state"><Icon name="server"/><h2>{move||if state.machines.get().is_empty(){"No machines yet"}else{"No matching machines"}}</h2><p>{move||if state.machines.get().is_empty(){"Add a machine to connect your services."}else{"Try another name, IP address or status."}}</p><button class="button button-primary" on:click=move|_|{if state.machines.get_untracked().is_empty(){state.add_machine();}else{query.set(String::new());filter.set("all");}}>{move||if state.machines.get().is_empty(){"Add machine"}else{"Clear filters"}}</button></div></Show></div>
    </section>}
}

#[component]
fn MachineSummary(state: DashboardState, machine: Machine) -> impl IntoView {
    let machine = StoredValue::new(machine);
    view! {<article class="glass machine-summary"><button class="machine-summary-link" aria-label=format!("Open {}",machine.get_value().name) on:click=move|_|state.open(machine.get_value(),false)><MachineGlyph state mac=machine.get_value().mac large=true/><h2>{machine.get_value().name}</h2><code>{machine.get_value().ip}</code><p>{format!("{} services",machine.get_value().port_forwards.len())}</p><span>"Open dashboard"<Icon name="arrow"/></span></button></article>}
}
