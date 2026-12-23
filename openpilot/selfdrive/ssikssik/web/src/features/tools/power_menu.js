// Reboot or power off from the Tools title. These are the endpoints Settings > Device already
// uses: the server refuses both with 409 while openpilot is engaged, and otherwise sets
// DoReboot/DoShutdown so manager shuts openpilot down before the device restarts or turns off.
// The page only reports that the request went in.

export const POWER_ACTIONS = Object.freeze({
  reboot: Object.freeze({
    endpoint: "/api/reboot",
    sentKey: "tools_power_reboot_sent",
    sentFallback: "Rebooting the device.",
  }),
  poweroff: Object.freeze({
    endpoint: "/api/poweroff",
    sentKey: "tools_power_off_sent",
    sentFallback: "Turning the device off.",
  }),
});

export function renderPowerNotice(button, pending, text, downloaded = false) {
  // A failed poll says nothing about whether the device has rebooted.
  if (!button || typeof pending !== "boolean") return;
  const notice = button.querySelector("#toolsPowerPending");
  if (!notice) return;
  const power = text("tools_power", "Power");
  const label = downloaded ? text("tools_apply_reboot", "Apply and reboot") : text("tools_power_pending", "Restart needed");
  button.classList.toggle("is-download-pending", downloaded);
  pending = pending || downloaded;
  notice.textContent = label;
  notice.hidden = !pending;
  button.classList.toggle("is-reboot-pending", pending);
  button.title = pending ? `${power} · ${label}` : power;
  button.setAttribute("aria-label", button.title);
}

export function powerMenuDialog(text, pending = false, downloaded = false) {
  const prompt = text("tools_power_prompt", "Restart or turn off the device. Not while openpilot is engaged.");
  return {
    mode: "choice",
    title: text("tools_power", "Power"),
    message: downloaded ? text("tools_power_downloaded", "Choose Apply and reboot to install the downloaded update.") + "\n\n" + prompt
      : pending ? text("tools_power_update_ready", "Restart the device to apply the update.") + "\n\n" + prompt : prompt,
    cancelLabel: text("cancel", "Cancel"),
    choiceLayout: "list",
    choices: [
      ...(downloaded ? [{ label: text("tools_apply_reboot", "Apply and reboot"), value: "apply" }] : []),
      { label: text("reboot", "Reboot"), value: "reboot" },
      { label: text("power_off", "Power Off"), value: "poweroff", danger: true, className: "tools-power-off" },
    ],
  };
}

export function powerErrorMessage(error, text) {
  if (error?.status === 409 && error?.errorCode === "drive_state_unknown") {
    return text("tools_power_state_unknown", "Cannot confirm openpilot is disengaged. Try again in a moment.");
  }
  if (error?.status === 409) return text("tools_power_engaged", "Disengage openpilot first.");
  return error?.message || text("failed", "Failed");
}

export async function runPowerMenu({ openDialog, post, toast, text, button = null, applyUpdate = null }) {
  const downloaded = Boolean(applyUpdate && button?.classList?.contains("is-download-pending"));
  const action = await openDialog(powerMenuDialog(text, button?.classList?.contains("is-reboot-pending"), downloaded));
  // Use the same separate warning and pinned commit as the update card.
  if (action === "apply" && downloaded) return applyUpdate();
  if (typeof action !== "string" || !Object.hasOwn(POWER_ACTIONS, action)) return null;
  const spec = POWER_ACTIONS[action];
  if (button) button.disabled = true;
  try {
    await post(spec.endpoint, {});
    toast(text(spec.sentKey, spec.sentFallback), { tone: "info" });
    return action;
  } catch (error) {
    toast(powerErrorMessage(error, text), { tone: "error" });
    return null;
  } finally {
    if (button) button.disabled = false;
  }
}
