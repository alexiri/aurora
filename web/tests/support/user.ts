// A few user gestures on top of testing-library's `fireEvent` (the repository has no user-event package).
import { act, fireEvent } from "@testing-library/react";

const value = (el: Element) => (el as HTMLInputElement | HTMLTextAreaElement).value;

export function setupUser() {
  return {
    /** A click; a Radix menu trigger opens on Enter, as with a keyboard. */
    async click(el: Element) {
      if (el.getAttribute("aria-haspopup") === "menu") fireEvent.keyDown(el, { key: "Enter" });
      else fireEvent.click(el);
      await act(async () => {});
    },
    async type(el: Element, text: string) {
      fireEvent.change(el, { target: { value: value(el) + text } });
      await act(async () => {});
    },
    async clear(el: Element) {
      fireEvent.change(el, { target: { value: "" } });
      await act(async () => {});
    },
    async selectOptions(el: Element, option: string) {
      fireEvent.change(el, { target: { value: option } });
      await act(async () => {});
    },
    async escape() {
      fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
      await act(async () => {});
    },
  };
}
