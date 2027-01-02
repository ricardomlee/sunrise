//! Only a mode index crosses the local IPC boundary. Both participants
//! independently resolve and validate the resulting Windows display path.
use super::*;
use sunrise_media_engine::modes::Mode;

pub(crate) fn select_mode(desired: Mode) -> Result<VddTarget> {
    let link = LINK.get().context("missing worker")?;
    let mut file = link.acquire()?;
    file.pending = true;
    request(
        &mut file,
        SELECT_MODE,
        desired.id().context("unknown mode")?,
    )?;
    let until = Instant::now() + Duration::from_secs(12);
    let mut words = [0u32; 4];
    for word in &mut words {
        let mut bytes = [0; 4];
        ensure!(
            read(&mut file, &mut bytes, until)?,
            "mode selection stopped"
        );
        *word = u32::from_le_bytes(bytes);
    }
    file.pending = false;
    let [lo, hi, id, actual] = words;
    let mode = Mode::from_id(actual).context("host rejected display mode")?;
    let output = VddTarget::bind_sole_output([lo, hi, id])?;
    ensure!(output.mode() == mode, "display changed during selection");
    Ok(output)
}

#[derive(Default)]
pub(super) struct Lease {
    power: Option<super::super::DisplayRequest>,
    prior: Option<Mode>,
    applied: Option<VddTarget>,
    restore_at: Option<Instant>,
}

impl Lease {
    pub(super) fn select(&mut self, index: u32) -> Result<VddTarget> {
        let desired = Mode::from_id(index).context("invalid display index")?;
        crate::session::ready()?;
        // Keep the virtual monitor awake through unassign/assign. The
        // capture-specific display request starts only after this handoff.
        if self.power.is_none() {
            self.power = Some(super::super::DisplayRequest::start()?);
        }
        self.closed();
        VddSource::wake_sole_output()?;
        let before = VddSource::checked_target()?;
        ensure!(
            before.is_only_output() && before.position()? == (0, 0),
            "sole Sunrise display required"
        );
        self.power
            .as_ref()
            .context("missing power request")?
            .reset_idle()?;
        if self.applied != Some(before) {
            self.prior = None;
            self.applied = None;
        }
        crate::session::ready()?;
        let output = match before.switch_sole(desired) {
            Ok(out) => out,
            Err(e) if before.is_only_output() => {
                tracing::warn!("Keeping current virtual display: {e:#}");
                before
            }
            Err(e) => return Err(e),
        };
        if output.mode() != desired && output != before {
            // A game picked a third mode. Do not undo its choice on disconnect.
            self.prior = None;
        } else if output != before {
            self.prior.get_or_insert(before.mode());
        }
        self.applied = Some(output);
        self.closed();
        crate::session::ready()?;
        Ok(output)
    }
    pub(super) fn check(&self, output: VddTarget) -> Result<()> {
        ensure!(
            self.applied.is_none_or(|t| t.same_path(output)),
            "Sunrise display changed after mode selection"
        );
        Ok(())
    }
    pub(super) fn closed(&mut self) {
        // Give in-place reconnects and capture recovery time to
        // reclaim the same output. No monitor changes in the frame loop.
        self.restore_at = Some(Instant::now() + Duration::from_secs(10));
    }
    pub(super) fn on_idle(&mut self) {
        if self.restore_at.is_some_and(|t| Instant::now() >= t) {
            self.restore();
        }
    }
    fn restore(&mut self) {
        self.restore_at = None;
        let _power = self.power.take();
        let (Some(output), Some(original)) = (self.applied.take(), self.prior.take()) else {
            return;
        };
        if output.mode() != original
            && crate::session::ready().is_ok()
            && output.is_only_output()
            && let Err(e) = VddSource::wake_sole_output().and_then(|_| output.switch_sole(original))
        {
            tracing::warn!("Could not restore the original Sunrise display: {e:#}");
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.restore();
    }
}
