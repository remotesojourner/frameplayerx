//! Which hands hand tracking follows rather than a held controller, as the
//! runtime reports through `XR_EXT_hand_tracking_data_source`.

use openxr as xr;
use std::mem::MaybeUninit;
use std::ptr;
use xr::sys::Handle as _;

pub(crate) struct HandSources {
    /// Left, right.
    trackers: [xr::HandTracker; 2],
    fp: xr::raw::HandTrackingEXT,
}

impl HandSources {
    /// None where the runtime lacks the extensions or a tracker.
    pub fn new<G>(session: &xr::Session<G>) -> Option<HandSources> {
        let exts = session.instance().exts();
        exts.ext_hand_tracking_data_source.as_ref()?;
        let fp = *exts.ext_hand_tracking.as_ref()?;
        // Both, so a controller's hand is located too and says it is one.
        let mut sources = [
            xr::sys::HandTrackingDataSourceEXT::UNOBSTRUCTED,
            xr::sys::HandTrackingDataSourceEXT::CONTROLLER,
        ];
        let info = xr::sys::HandTrackingDataSourceInfoEXT {
            ty: xr::sys::HandTrackingDataSourceInfoEXT::TYPE,
            next: ptr::null(),
            requested_data_source_count: sources.len() as u32,
            requested_data_sources: sources.as_mut_ptr(),
        };
        let make = |hand| {
            let create = xr::sys::HandTrackerCreateInfoEXT {
                ty: xr::sys::HandTrackerCreateInfoEXT::TYPE,
                next: &info as *const _ as *const _,
                hand,
                hand_joint_set: xr::sys::HandJointSetEXT::DEFAULT,
            };
            let mut handle = xr::sys::HandTrackerEXT::NULL;
            // SAFETY: `create` and the source list it points to outlive the
            // call; `handle` is written only on success.
            let r = unsafe { (fp.create_hand_tracker)(session.as_raw(), &create, &mut handle) };
            if r.into_raw() < 0 {
                log::warn!("no hand tracker for telling hands from controllers: {r:?}");
                return None;
            }
            // SAFETY: just created on `session`, and owned by nothing else.
            Some(unsafe { xr::HandTracker::from_raw(session, handle) })
        };
        Some(HandSources {
            trackers: [make(xr::Hand::LEFT)?, make(xr::Hand::RIGHT)?],
            fp,
        })
    }

    /// Whether hand tracking follows each hand at `time`.
    pub fn tracked(&self, base: &xr::Space, time: xr::Time) -> [bool; 2] {
        self.trackers.each_ref().map(|tracker| {
            let mut state = xr::sys::HandTrackingDataSourceStateEXT {
                ty: xr::sys::HandTrackingDataSourceStateEXT::TYPE,
                next: ptr::null_mut(),
                is_active: xr::sys::FALSE,
                data_source: xr::sys::HandTrackingDataSourceEXT::from_raw(0),
            };
            let mut joints = MaybeUninit::<xr::HandJointLocations>::uninit();
            let mut located = xr::sys::HandJointLocationsEXT {
                ty: xr::sys::HandJointLocationsEXT::TYPE,
                next: &mut state as *mut _ as *mut _,
                is_active: xr::sys::FALSE,
                joint_count: xr::HAND_JOINT_COUNT as u32,
                joint_locations: joints.as_mut_ptr() as *mut _,
            };
            let info = xr::sys::HandJointsLocateInfoEXT {
                ty: xr::sys::HandJointsLocateInfoEXT::TYPE,
                next: ptr::null(),
                base_space: base.as_raw(),
                time,
            };
            // SAFETY: the tracker belongs to the session `base` is in, and
            // the joint array and source state outlive the call.
            let r = unsafe { (self.fp.locate_hand_joints)(tracker.as_raw(), &info, &mut located) };
            r.into_raw() >= 0
                && state.is_active != xr::sys::FALSE
                && state.data_source == xr::sys::HandTrackingDataSourceEXT::UNOBSTRUCTED
        })
    }
}
