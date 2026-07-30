export function createNavigationGuard({ eventTarget = globalThis.window, shouldConfirm } = {}) {
  let attached = false;

  const handleBeforeUnload = (event) => {
    if (!shouldConfirm?.()) {
      return;
    }
    event.preventDefault();
    event.returnValue = "";
  };

  function sync() {
    const nextAttached = Boolean(eventTarget?.addEventListener && shouldConfirm?.());
    if (nextAttached === attached) {
      return attached;
    }
    if (nextAttached) {
      eventTarget.addEventListener("beforeunload", handleBeforeUnload);
    } else {
      eventTarget?.removeEventListener?.("beforeunload", handleBeforeUnload);
    }
    attached = nextAttached;
    return attached;
  }

  function dispose() {
    if (attached) {
      eventTarget?.removeEventListener?.("beforeunload", handleBeforeUnload);
      attached = false;
    }
  }

  return { sync, dispose, isAttached: () => attached };
}
