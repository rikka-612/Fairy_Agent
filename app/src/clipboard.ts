const copyTimers = new WeakMap<HTMLButtonElement, number>();

export async function copyFromButton(button: HTMLButtonElement, text: string) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // Some WebViews do not expose the async clipboard on the app origin.
    const input = document.createElement("textarea");
    input.value = text;
    input.style.cssText = "position:fixed;opacity:0;inset:0 auto auto 0;pointer-events:none";
    input.readOnly = true;
    const focused = document.activeElement;
    document.body.append(input);
    input.select();
    try {
      if (!document.execCommand("copy")) return false;
    } catch {
      return false;
    } finally {
      input.remove();
      if (focused instanceof HTMLElement) focused.focus({ preventScroll: true });
    }
  }
  button.dataset.copied = "";
  window.clearTimeout(copyTimers.get(button));
  copyTimers.set(button, window.setTimeout(() => {
    delete button.dataset.copied;
    copyTimers.delete(button);
  }, 1200));
  return true;
}
