use crate::{
    api::{self, TurnOffError},
    models::{Machine, PortForward, ShutdownSetupStatus},
};
use leptos::prelude::*;
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Weak},
};

type WriteLock = futures::lock::Mutex<()>;
type WriteLocks = HashMap<(String, Option<u16>), Weak<WriteLock>>;

fn write_lock(entries: &mut WriteLocks, mac: &str, port: Option<u16>) -> Arc<WriteLock> {
    let entry = entries.entry((mac.to_owned(), port)).or_default();
    entry.upgrade().unwrap_or_else(|| {
        let lock = Arc::new(WriteLock::new(()));
        *entry = Arc::downgrade(&lock);
        lock
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MachineStatus {
    Checking,
    Online,
    Unreachable,
    Error,
}
impl MachineStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking...",
            Self::Online => "Online",
            Self::Unreachable => "Unreachable",
            Self::Error => "Status unavailable",
        }
    }
}

#[derive(Clone)]
pub enum DialogView {
    Service {
        machine: Box<Machine>,
        service: Option<crate::models::PortForward>,
    },
    Shutdown {
        machine: Box<Machine>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationStage {
    Welcome,
    Choose,
    Identity,
    Install,
    Resume,
    Success,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DashboardRoute {
    #[default]
    Services,
    Machines,
    Machine {
        mac: String,
        tab: String,
    },
}
impl DashboardRoute {
    pub fn path(&self) -> String {
        match self {
            Self::Services => "/".into(),
            Self::Machines => "/machines".into(),
            Self::Machine { mac, tab } => format!("/machines/{mac}/{tab}"),
        }
    }
    pub fn from_path(path: &str) -> Self {
        let parts: Vec<_> = path.trim_matches('/').split('/').collect();
        match parts.as_slice() {
            ["machines"] => Self::Machines,
            ["machines", mac, tail @ ..] => Self::Machine {
                mac: js_sys::decode_uri_component(mac)
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_else(|| mac.to_string()),
                tab: tail.first().unwrap_or(&"services").to_string(),
            },
            _ => Self::Services,
        }
    }
}
#[derive(Clone, Copy)]
pub struct DashboardState {
    pub route: RwSignal<DashboardRoute>,
    pub registration: RwSignal<Option<RegistrationStage>>,
    pub draft_machine: RwSignal<Machine>,
    pub onboarding: RwSignal<Option<wakezilla_common::OnboardingState>>,
    pub onboarding_epoch: RwSignal<u64>,
    pub registration_save_id: RwSignal<u64>,
    pub shutdown_setup_epoch: RwSignal<u64>,
    pub navigate: StoredValue<Option<Callback<String>>>,
    pub machines: RwSignal<Vec<Machine>>,
    pub statuses: RwSignal<HashMap<String, MachineStatus>>,
    pub pending: RwSignal<HashMap<String, bool>>,
    pub dialog: RwSignal<Option<DialogView>>,
    pub discovery: RwSignal<Option<Machine>>,
    pub loading: RwSignal<bool>,
    pub error: RwSignal<Option<String>>,
    pub refresh: RwSignal<u64>,
    pub status_epoch: RwSignal<u64>,
    pub toast: RwSignal<Option<(String, bool)>>,
    toast_id: RwSignal<u64>,
    owner: StoredValue<Option<Owner>>,
    write_locks: StoredValue<WriteLocks>,
}
impl DashboardState {
    pub fn new() -> Self {
        Self {
            route: RwSignal::new(DashboardRoute::Services),
            registration: RwSignal::new(None),
            draft_machine: RwSignal::new(super::new_machine()),
            onboarding: RwSignal::new(None),
            onboarding_epoch: RwSignal::new(0),
            registration_save_id: RwSignal::new(0),
            shutdown_setup_epoch: RwSignal::new(0),
            navigate: StoredValue::new(None),
            machines: RwSignal::new(vec![]),
            statuses: RwSignal::new(HashMap::new()),
            pending: RwSignal::new(HashMap::new()),
            dialog: RwSignal::new(None),
            discovery: RwSignal::new(None),
            loading: RwSignal::new(true),
            error: RwSignal::new(None),
            refresh: RwSignal::new(0),
            status_epoch: RwSignal::new(0),
            toast: RwSignal::new(None),
            toast_id: RwSignal::new(0),
            owner: StoredValue::new(Owner::current()),
            write_locks: StoredValue::new(HashMap::new()),
        }
    }
    pub fn set_onboarding(self, progress: wakezilla_common::OnboardingState) {
        self.onboarding_epoch.update(|epoch| *epoch += 1);
        self.onboarding.set(Some(progress));
    }
    pub fn spawn(self, future: impl Future<Output = ()> + 'static) {
        self.owner.with_value(move |owner| {
            if let Some(owner) = owner {
                owner.with(move || leptos::task::spawn_local_scoped_with_cancellation(future));
            } else {
                leptos::task::spawn_local(future);
            }
        });
    }
    pub fn open(self, machine: Machine, creating: bool) {
        if creating {
            self.draft_machine.set(machine);
            self.registration.set(Some(RegistrationStage::Identity));
        } else {
            self.go(DashboardRoute::Machine {
                mac: machine.mac,
                tab: "services".into(),
            });
        }
    }
    pub fn go(self, route: DashboardRoute) {
        self.discovery.set(None);
        self.registration.set(None);
        self.dialog.set(None);
        self.route.set(route.clone());
        if let Some(navigate) = self.navigate.get_value() {
            navigate.run(route.path());
        }
    }
    pub fn add_machine(self) {
        self.draft_machine.set(super::new_machine());
        self.registration.set(Some(RegistrationStage::Choose));
    }
    pub fn edit_service(self, machine: Machine, service: Option<crate::models::PortForward>) {
        self.dialog.set(Some(DialogView::Service {
            machine: Box::new(machine),
            service,
        }));
    }
    pub fn open_services(self, machine: Machine) {
        self.go(DashboardRoute::Machine {
            mac: machine.mac.clone(),
            tab: "services".into(),
        });
        self.discovery.set(Some(machine));
    }
    pub fn status(self, mac: &str) -> MachineStatus {
        self.statuses
            .with(|items| items.get(mac).copied().unwrap_or(MachineStatus::Checking))
    }
    pub fn notify(self, message: impl Into<String>, error: bool) {
        self.toast_id.update(|id| *id += 1);
        let id = self.toast_id.get_untracked();
        self.toast.set(Some((message.into(), error)));
        self.spawn(async move {
            gloo_timers::future::TimeoutFuture::new(7000).await;
            if self.toast_id.get_untracked() == id {
                self.toast.set(None);
            }
        });
    }
    pub fn saved(self, original_mac: &str, machine: Machine, creating: bool) {
        self.status_epoch.update(|epoch| *epoch += 1);
        let pending = self
            .onboarding
            .get_untracked()
            .filter(|progress| {
                progress
                    .pending_machine
                    .as_ref()
                    .is_some_and(|pending| pending.mac == original_mac)
            })
            .map(|mut progress| {
                let pending_changed = original_mac != machine.mac || !progress.pending_registered;
                progress.pending_machine = Some(machine.clone());
                progress.pending_registered = true;
                (progress, pending_changed)
            });
        let mut applied = false;
        self.machines.update(|machines| {
            if creating {
                machines.insert(0, machine);
                applied = true;
            } else if let Some(existing) = machines
                .iter_mut()
                .find(|existing| existing.mac == original_mac)
            {
                *existing = machine;
                applied = true;
            }
        });
        if applied
            && let Some((progress, pending_changed)) = pending
            && self.onboarding.get_untracked().as_ref() != Some(&progress)
        {
            if pending_changed {
                self.set_onboarding(progress);
            } else {
                // Refreshing a machine's details does not start a new setup.
                self.onboarding.set(Some(progress));
            }
        }
    }
    pub fn machine_write_lock(self, mac: &str) -> Arc<WriteLock> {
        self.write_locks
            .try_update_value(|entries| {
                entries.retain(|_, lock| lock.strong_count() > 0);
                write_lock(entries, mac, None)
            })
            .unwrap_or_default()
    }
    pub fn spawn_service_write(
        self,
        mac: &str,
        ports: impl IntoIterator<Item = u16>,
        future: impl Future<Output = ()> + 'static,
    ) {
        let mut ports: Vec<_> = ports.into_iter().collect();
        ports.sort_unstable();
        ports.dedup();
        let mut locks = Vec::with_capacity(ports.len());
        self.write_locks.update_value(|entries| {
            entries.retain(|_, lock| lock.strong_count() > 0);
            for port in ports {
                locks.push(write_lock(entries, mac, Some(port)));
            }
        });
        self.spawn(async move {
            // Acquire ports in the same order for edits and batch imports.
            let mut guards = Vec::with_capacity(locks.len());
            for lock in locks {
                guards.push(lock.lock_owned().await);
            }
            future.await;
        });
    }
    pub fn save_service_changes(
        self,
        mac: &str,
        removed_port: Option<u16>,
        services: impl IntoIterator<Item = PortForward>,
    ) {
        let Some(mut machine) = self
            .machines
            .with_untracked(|machines| machines.iter().find(|machine| machine.mac == mac).cloned())
        else {
            return;
        };
        if let Some(port) = removed_port {
            machine
                .port_forwards
                .retain(|service| service.local_port != port);
        }
        // A response can contain older values for the services it did not change.
        for service in services {
            if let Some(current) = machine
                .port_forwards
                .iter_mut()
                .find(|current| current.local_port == service.local_port)
            {
                *current = service;
            } else {
                machine.port_forwards.push(service);
            }
        }
        self.saved(mac, machine, false);
    }
    /// `false` when another power command still runs.
    fn begin_power(self, mac: &str, wake: bool) -> bool {
        if self
            .pending
            .with_untracked(|pending| pending.contains_key(mac))
        {
            return false;
        }
        self.pending.update(|pending| {
            pending.insert(mac.to_owned(), wake);
        });
        self.status_epoch.update(|epoch| *epoch += 1);
        true
    }
    fn end_power(self, mac: &str) {
        self.pending.update(|pending| {
            pending.remove(mac);
        });
    }
    pub fn wake(self, machine: Machine) {
        if !self.begin_power(&machine.mac, true) {
            return;
        }
        self.spawn(async move {
            match api::wake_machine(&machine.mac).await {
                Ok(_) => self.follow_power(machine, true).await,
                Err(error) => {
                    self.end_power(&machine.mac);
                    self.notify(error, true);
                }
            }
        });
    }
    /// Returns the machine's answer, so the caller can show why it refused.
    pub async fn shut_down(self, machine: Machine, force: bool) -> Result<(), TurnOffError> {
        if !self.begin_power(&machine.mac, false) {
            return Err(TurnOffError::Failed(
                "Another power command is still running.".into(),
            ));
        }
        match api::turn_off_machine(&machine.mac, force).await {
            Ok(()) => {
                self.spawn(self.follow_power(machine, false));
                Ok(())
            }
            Err(error) => {
                self.end_power(&machine.mac);
                Err(error)
            }
        }
    }
    async fn follow_power(self, machine: Machine, wake: bool) {
        self.notify("Command sent. Waiting for the machine to respond...", false);
        for _ in 0..20 {
            gloo_timers::future::TimeoutFuture::new(3000).await;
            if let Ok(online) = api::get_machine_status(&machine.mac).await
                && online == wake
            {
                self.status_epoch.update(|epoch| *epoch += 1);
                self.statuses.update(|statuses| {
                    statuses.insert(
                        machine.mac.clone(),
                        if online {
                            MachineStatus::Online
                        } else {
                            MachineStatus::Unreachable
                        },
                    );
                });
                self.end_power(&machine.mac);
                self.notify(
                    if online {
                        format!("{} is online.", machine.name)
                    } else {
                        format!("{} stopped responding to the dashboard.", machine.name)
                    },
                    false,
                );
                return;
            }
        }
        self.end_power(&machine.mac);
        self.notify(
            "The command was sent, but the status change has not been confirmed yet.",
            true,
        );
    }
}

pub fn client_ready(status: ShutdownSetupStatus) -> bool {
    matches!(
        status,
        ShutdownSetupStatus::Verified | ShutdownSetupStatus::Legacy
    )
}
