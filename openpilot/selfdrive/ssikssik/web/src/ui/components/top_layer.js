// A showModal() <dialog> sits in the browser's top layer: it covers every page-level element whatever its z-index,
// and makes them inert. A shared surface (#appDialog, the toast host) must move inside the open dialog to be usable.
export function createTopLayerMount(element, documentRoot, { onCancel } = {}) {
  let host = null;
  let home = null;
  let next = null;

  // Document order is not opening order. Only the topmost modal dialog (or its backdrop) can be hit.
  function topmost() {
    const open = Array.from(documentRoot?.querySelectorAll?.("dialog[open]") ?? []);
    const hit = open.length > 1 ? documentRoot.elementFromPoint?.(0, 0)?.closest?.("dialog[open]") : null;
    return hit ?? open.at(-1) ?? null;
  }

  // Closing the host must not take the surface with it. The event is late: the host may already be open again.
  function onHostClose() {
    if (!host.open) raise();
  }

  function restore() {
    if (!host) return;
    host.removeEventListener("close", onHostClose);
    if (onCancel) host.removeEventListener("cancel", onCancel, true);
    host = null;
    home.insertBefore(element, next?.parentNode === home ? next : null);
  }

  function raise() {
    const top = topmost();
    if (!element || top === host) return;
    restore();
    if (!top) return;
    home = element.parentNode;
    next = element.nextSibling;
    host = top;
    host.append(element);
    host.addEventListener("close", onHostClose);
    if (onCancel) host.addEventListener("cancel", onCancel, true);
  }

  return Object.freeze({ raise, restore });
}
