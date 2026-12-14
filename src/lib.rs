//! A streaming binaural renderer for pre-decoded 48 kHz scenes.
pub mod adm;
mod binaural_core;
mod sofa;
pub use binaural_core::{
    Renderer, SUB_HOP, adm_xyz_to_listener_unit, spherical_deg_to_listener_unit,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct Settings {
    /// Opt in to direct-path trajectory sampling on calibrated D1.
    pub d1_direct_rays: bool,
}
