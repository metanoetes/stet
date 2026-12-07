import type { SettingsUnavailableReason } from "../storage";

/** Why the privileged controls are disabled, in words. Shown next to the panel, never hidden. (Settings and Taste share it.) */
export function unavailableReasonText(reason: SettingsUnavailableReason): string {
  switch (reason) {
    case "desktop_only":
      return "Desktop only. The browser build has no keychain, no store and no network transport, so nothing here can be read, saved or tested.";
    case "vault_unavailable":
      return "The vault did not open on this device, so settings cannot be read or saved. See the status badge.";
  }
}
