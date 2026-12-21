use std::{cell::RefCell, rc::Rc};

use smithay::{
    backend::drm::{DrmDevice, DrmNode},
    reexports::{
        drm::control::{Device as _, connector, crtc},
        wayland_server::DisplayHandle,
    },
    wayland::drm_lease::{
        DrmLease, DrmLeaseBuilder, DrmLeaseHandler, DrmLeaseRequest, DrmLeaseState, LeaseRejected,
    },
};

use crate::{drm::Backend, state::State};

/// Lends VR headsets to the apps that drive them, since they aren't screens for the desktop.
pub struct Leasing {
    state: DrmLeaseState,
    node: DrmNode,
    backend: Rc<RefCell<Backend>>,
    headsets: Vec<connector::Handle>,
    leases: Vec<DrmLease>,
}

pub fn headset(drm: &DrmDevice, connector: connector::Handle) -> bool {
    crate::drm::property(drm, connector, b"non-desktop") == Some(1)
}

impl Leasing {
    pub(crate) fn new(display: &DisplayHandle, node: DrmNode, backend: Rc<RefCell<Backend>>) -> Option<Self> {
        let state = DrmLeaseState::new::<State>(display, &node)
            .inspect_err(|e| tracing::warn!("headsets can't be lent to apps: {e}"))
            .ok()?;
        let mut leasing = Self { state, node, backend, headsets: Vec::new(), leases: Vec::new() };
        leasing.scan();
        Some(leasing)
    }

    pub fn crtcs(&self) -> Vec<crtc::Handle> {
        self.leases.iter().flat_map(|l| l.crtcs().copied()).collect()
    }

    /// Offers plugged in headsets to apps, and takes back unplugged ones.
    pub fn scan(&mut self) {
        let backend = self.backend.borrow();
        let drm = &backend.drm;
        let Ok(resources) = drm.resource_handles() else { return };
        let plugged: Vec<connector::Info> = resources
            .connectors()
            .iter()
            .filter_map(|c| drm.get_connector(*c, false).ok())
            .filter(|c| c.state() == connector::State::Connected && headset(drm, c.handle()))
            .collect();
        for gone in self.headsets.extract_if(.., |h| !plugged.iter().any(|c| c.handle() == *h)) {
            tracing::info!(?gone, "headset unplugged");
            self.state.withdraw_connector(gone);
        }
        for connector in plugged {
            if self.headsets.contains(&connector.handle()) {
                continue;
            }
            let names = crate::drm::edid(drm, connector.handle()).map(|edid| crate::settings::edid(&edid));
            let description = names
                .map(|n| [n.make, n.model].into_iter().flatten().collect::<Vec<_>>().join(" "))
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| "VR headset".into());
            let name = crate::drm::connector_name(&connector);
            tracing::info!(name, description, "headset plugged in");
            self.state.add_connector::<State>(connector.handle(), name, description);
            self.headsets.push(connector.handle());
        }
    }

    pub fn suspend(&mut self) {
        self.state.suspend();
    }

    pub fn resume(&mut self) {
        self.state.resume::<State>();
    }

    fn request(&self, request: DrmLeaseRequest) -> Result<DrmLeaseBuilder, LeaseRejected> {
        let backend = self.backend.borrow();
        let drm = &backend.drm;
        let resources = drm.resource_handles().map_err(LeaseRejected::with_cause)?;
        let mut taken: Vec<crtc::Handle> = backend.screens.iter().map(|s| s.crtc).collect();
        taken.extend(self.leases.iter().flat_map(|l| l.crtcs().copied()));
        let mut builder = DrmLeaseBuilder::new(drm);
        for handle in request.connectors {
            if !self.headsets.contains(&handle) {
                tracing::warn!(?handle, "an app asked to borrow a screen");
                return Err(LeaseRejected::default());
            }
            let info = drm.get_connector(handle, false).map_err(LeaseRejected::with_cause)?;
            let crtc = info
                .encoders()
                .iter()
                .filter_map(|e| drm.get_encoder(*e).ok())
                .flat_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()))
                .find(|crtc| !taken.contains(crtc))
                .ok_or_else(|| {
                    tracing::warn!(?handle, "no display controller left for the headset");
                    LeaseRejected::default()
                })?;
            let planes = drm.planes(&crtc).map_err(LeaseRejected::with_cause)?;
            let (primary, claim) = planes
                .primary
                .iter()
                .find_map(|p| drm.claim_plane(p.handle, crtc).map(|claim| (p.handle, claim)))
                .ok_or_else(LeaseRejected::default)?;
            builder.add_connector(handle);
            builder.add_crtc(crtc);
            builder.add_plane(primary, claim);
            if let Some((cursor, claim)) =
                planes.cursor.iter().find_map(|p| drm.claim_plane(p.handle, crtc).map(|claim| (p.handle, claim)))
            {
                builder.add_plane(cursor, claim);
            }
            taken.push(crtc);
        }
        Ok(builder)
    }
}

impl DrmLeaseHandler for State {
    fn drm_lease_state(&mut self, node: DrmNode) -> Option<&mut DrmLeaseState> {
        self.leasing.as_mut().filter(|l| l.node == node).map(|l| &mut l.state)
    }

    fn lease_request(&mut self, _: DrmNode, request: DrmLeaseRequest) -> Result<DrmLeaseBuilder, LeaseRejected> {
        self.leasing.as_ref().ok_or_else(LeaseRejected::default)?.request(request)
    }

    fn new_active_lease(&mut self, _: DrmNode, lease: DrmLease) {
        if let Some(leasing) = self.leasing.as_mut() {
            tracing::info!(id = lease.id(), "lent a headset");
            leasing.leases.push(lease);
        }
    }

    fn lease_destroyed(&mut self, _: DrmNode, id: u32) {
        if let Some(leasing) = self.leasing.as_mut() {
            leasing.leases.retain(|l| l.id() != id);
        }
    }
}
