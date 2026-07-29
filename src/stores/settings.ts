import { defineStore } from "pinia";
import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";

export type FloatingIcon = string;

/** Sound file discovered in the resources directory. */
export interface SoundInfo {
  name: string;
  extension: string;
}

export const useSettingsStore = defineStore("settings", () => {
  const floatingIcon = ref<string>(
    localStorage.getItem("floatingIcon") || "eagle"
  );
  const idleSound = ref<string>(
    localStorage.getItem("idleSound") || "Glass"
  );
  const permissionSound = ref<string>(
    localStorage.getItem("permissionSound") || "Hero"
  );
  const logToFile = ref<boolean>(true);
  const autoApprove = ref<boolean>(
    localStorage.getItem("autoApprove") === "true"
  );
  // Neither of these is mirrored in localStorage: the backend persists them to
  // config.toml and acts on them at startup, so a second copy here could only
  // ever disagree with what the app is actually doing.
  const preventSleep = ref<boolean>(true);
  const availableSounds = ref<SoundInfo[]>([]);
  const soundsLoaded = ref(false);

  function setFloatingIcon(icon: string) {
    floatingIcon.value = icon;
    localStorage.setItem("floatingIcon", icon);
  }

  function setIdleSound(sound: string) {
    idleSound.value = sound;
    localStorage.setItem("idleSound", sound);
    invoke("set_sound_preference", { kind: "idle", name: sound }).catch(() => {});
  }

  function setPermissionSound(sound: string) {
    permissionSound.value = sound;
    localStorage.setItem("permissionSound", sound);
    invoke("set_sound_preference", { kind: "permission", name: sound }).catch(() => {});
  }

  async function loadAvailableSounds() {
    if (soundsLoaded.value) return;
    try {
      availableSounds.value = await invoke<SoundInfo[]>("list_available_sounds");
      soundsLoaded.value = true;
    } catch {
      // Fallback: use hardcoded defaults if backend unavailable
      const defaults: SoundInfo[] = [
        "Glass", "Hero", "Blow", "Bottle", "Frog", "Funk",
        "Morse", "Ping", "Pop", "Purr", "Sosumi", "Submarine", "Tink",
      ].map((name) => ({ name, extension: "aiff" }));
      availableSounds.value = defaults;
      soundsLoaded.value = true;
    }
    // Sync stored preferences to backend on load
    invoke("set_sound_preference", { kind: "idle", name: idleSound.value }).catch(() => {});
    invoke("set_sound_preference", { kind: "permission", name: permissionSound.value }).catch(() => {});
  }

  async function reloadSounds() {
    soundsLoaded.value = false;
    await loadAvailableSounds();
  }

  /** Read the persisted log-to-file state from the backend. */
  async function loadLogToFile() {
    try {
      logToFile.value = await invoke<boolean>("get_log_to_file");
    } catch {
      // Leave the default in place; the backend is the source of truth.
    }
  }

  /**
   * Toggle log-to-file, reverting the UI if the backend cannot apply it —
   * showing "on" while nothing is written is what made the 2026-07-28 incident
   * hard to diagnose.
   */
  async function setLogToFile(enabled: boolean) {
    const previous = logToFile.value;
    logToFile.value = enabled;
    try {
      await invoke("set_log_to_file", { enabled });
    } catch {
      logToFile.value = previous;
    }
  }

  function setAutoApprove(enabled: boolean) {
    autoApprove.value = enabled;
    localStorage.setItem("autoApprove", String(enabled));
    invoke("set_auto_approve", { enabled }).catch(() => {});
  }

  function syncAutoApprove() {
    invoke("set_auto_approve", { enabled: autoApprove.value }).catch(() => {});
  }

  /** Read the persisted prevent-sleep state from the backend. */
  async function loadPreventSleep() {
    try {
      preventSleep.value = await invoke<boolean>("get_prevent_sleep");
    } catch {
      // Leave the default in place; the backend is the source of truth and will
      // be asked again next time the settings window opens.
    }
  }

  /**
   * Toggle prevent-sleep, reverting the UI if the backend cannot apply it —
   * showing "on" while the Mac still sleeps is the failure this feature exists
   * to prevent.
   */
  async function setPreventSleep(enabled: boolean) {
    const previous = preventSleep.value;
    preventSleep.value = enabled;
    try {
      await invoke("set_prevent_sleep", { enabled });
    } catch {
      preventSleep.value = previous;
    }
  }

  return {
    floatingIcon, setFloatingIcon,
    idleSound, setIdleSound,
    permissionSound, setPermissionSound,
    logToFile, loadLogToFile, setLogToFile,
    autoApprove, setAutoApprove, syncAutoApprove,
    preventSleep, loadPreventSleep, setPreventSleep,
    availableSounds, soundsLoaded, loadAvailableSounds, reloadSounds,
  };
});