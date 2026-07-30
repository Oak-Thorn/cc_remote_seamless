import { describe, it, expect, beforeEach, vi } from "vitest";
import { setActivePinia, createPinia } from "pinia";
import { invoke } from "@tauri-apps/api/core";
import { useSettingsStore, type FloatingIcon, type SoundInfo } from "../settings";

// Mock Tauri invoke
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn().mockResolvedValue([
    { name: "Glass", extension: "aiff" },
    { name: "Hero", extension: "aiff" },
    { name: "Blow", extension: "aiff" },
    { name: "Bottle", extension: "aiff" },
    { name: "Frog", extension: "aiff" },
    { name: "Funk", extension: "aiff" },
    { name: "Morse", extension: "aiff" },
    { name: "Ping", extension: "aiff" },
    { name: "Pop", extension: "aiff" },
    { name: "Purr", extension: "aiff" },
    { name: "Sosumi", extension: "aiff" },
    { name: "Submarine", extension: "aiff" },
    { name: "Tink", extension: "aiff" },
  ] as SoundInfo[]),
}));

describe("useSettingsStore", () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
  });

  describe("defaults", () => {
    it("has idleSound default 'Glass'", () => {
      const store = useSettingsStore();
      expect(store.idleSound).toBe("Glass");
    });

    it("has permissionSound default 'Hero'", () => {
      const store = useSettingsStore();
      expect(store.permissionSound).toBe("Hero");
    });

    it("has floatingIcon default 'eagle'", () => {
      const store = useSettingsStore();
      expect(store.floatingIcon).toBe("eagle");
    });

    it("starts with empty availableSounds and soundsLoaded false", () => {
      const store = useSettingsStore();
      expect(store.availableSounds).toEqual([]);
      expect(store.soundsLoaded).toBe(false);
    });

    it("has logToFile default true", () => {
      // The log is the only evidence when something fails remotely, and it is
      // worthless if it was not being written; the backend defaults it on too.
      const store = useSettingsStore();
      expect(store.logToFile).toBe(true);
    });

    it("has autoApprove default false", () => {
      const store = useSettingsStore();
      expect(store.autoApprove).toBe(false);
    });
  });

  describe("logToFile", () => {
    it("loads the value from the backend rather than localStorage", async () => {
      // Arrange — a stale localStorage value must not win over config.toml,
      // which the backend reads at startup and acts on before any window exists.
      localStorage.setItem("logToFile", "true");
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockResolvedValueOnce(false);
      const store = useSettingsStore();

      // Act
      await store.loadLogToFile();

      // Assert
      expect(invoke).toHaveBeenCalledWith("get_log_to_file");
      expect(store.logToFile).toBe(false);
    });

    it("invokes the backend when toggled", () => {
      const store = useSettingsStore();
      vi.mocked(invoke).mockClear();
      store.setLogToFile(false);
      expect(store.logToFile).toBe(false);
      expect(invoke).toHaveBeenCalledWith("set_log_to_file", { enabled: false });
    });

    it("reverts the toggle when the backend rejects the change", async () => {
      // Arrange — claiming logs are on while nothing is written is the exact
      // failure mode that made the 2026-07-28 incident hard to diagnose.
      const store = useSettingsStore();
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockRejectedValueOnce(new Error("config read-only"));

      // Act
      await store.setLogToFile(false);

      // Assert
      expect(store.logToFile).toBe(true);
    });

    it("does not write to localStorage", async () => {
      // The backend owns this now; a second copy could only ever disagree.
      const store = useSettingsStore();
      await store.setLogToFile(false);
      expect(localStorage.getItem("logToFile")).toBeNull();
    });
  });

  describe("setAutoApprove", () => {
    it("updates the ref and persists to localStorage", () => {
      const store = useSettingsStore();
      store.setAutoApprove(true);
      expect(store.autoApprove).toBe(true);
      expect(localStorage.getItem("autoApprove")).toBe("true");
    });

    it("invokes backend with enabled flag", () => {
      const store = useSettingsStore();
      vi.mocked(invoke).mockClear();
      store.setAutoApprove(true);
      expect(invoke).toHaveBeenCalledWith("set_auto_approve", { enabled: true });
    });

    it("syncAutoApprove pushes the current value to the backend", () => {
      localStorage.setItem("autoApprove", "true");
      setActivePinia(createPinia());
      const store = useSettingsStore();
      vi.mocked(invoke).mockClear();
      store.syncAutoApprove();
      expect(invoke).toHaveBeenCalledWith("set_auto_approve", { enabled: true });
    });

    it("restores autoApprove from localStorage on new store creation", () => {
      localStorage.setItem("autoApprove", "true");
      setActivePinia(createPinia());
      const store = useSettingsStore();
      expect(store.autoApprove).toBe(true);
    });
  });

  describe("preventSleep", () => {
    it("defaults to true before the backend answers", () => {
      // The machine must stay reachable unless the user opts out; a default of
      // false would silently reintroduce the dropped-message failure.
      const store = useSettingsStore();
      expect(store.preventSleep).toBe(true);
    });

    it("loads the value from the backend rather than localStorage", async () => {
      // Arrange — a stale localStorage value must not win over the backend,
      // which is the source of truth (it persists to config.toml).
      localStorage.setItem("preventSleep", "true");
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockResolvedValueOnce(false);
      const store = useSettingsStore();

      // Act
      await store.loadPreventSleep();

      // Assert
      expect(invoke).toHaveBeenCalledWith("get_prevent_sleep");
      expect(store.preventSleep).toBe(false);
    });

    it("invokes the backend when toggled", () => {
      const store = useSettingsStore();
      vi.mocked(invoke).mockClear();
      store.setPreventSleep(false);
      expect(store.preventSleep).toBe(false);
      expect(invoke).toHaveBeenCalledWith("set_prevent_sleep", { enabled: false });
    });

    it("reverts the toggle when the backend rejects the change", async () => {
      // Arrange — if the assertion cannot be persisted, the UI must not claim it
      // was: the user would think the Mac stays awake when it does not.
      const store = useSettingsStore();
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockRejectedValueOnce(new Error("config read-only"));

      // Act
      await store.setPreventSleep(false);

      // Assert
      expect(store.preventSleep).toBe(true);
    });
  });

  describe("clarifyTimeout", () => {
    it("defaults to 590 seconds before the backend answers", () => {
      // 590s 是 CC hook timeout=600 允许的上限，也是后端默认值
      const store = useSettingsStore();
      expect(store.clarifyTimeout).toBe(590);
    });

    it("loads the value from the backend", async () => {
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockResolvedValueOnce(120);
      const store = useSettingsStore();

      await store.loadClarifyTimeout();

      expect(invoke).toHaveBeenCalledWith("get_clarify_timeout");
      expect(store.clarifyTimeout).toBe(120);
    });

    it("adopts the clamped value the backend returns", async () => {
      // 后端把越界值钳制后回传；UI 必须显示实际生效的秒数
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockResolvedValueOnce(590);
      const store = useSettingsStore();

      await store.setClarifyTimeout(99999);

      expect(invoke).toHaveBeenCalledWith("set_clarify_timeout", { secs: 99999 });
      expect(store.clarifyTimeout).toBe(590);
    });

    it("reverts when the backend rejects the change", async () => {
      // 显示 30s 而实际等 590s 会让用户误判 Agent 卡住了。
      // 设置到非默认值再拒绝来验证真的恢复了，而非巧合默认值相同。
      const store = useSettingsStore();
      vi.mocked(invoke).mockClear();

      // Set to a non-default value and await the successful update
      vi.mocked(invoke).mockResolvedValueOnce(120);
      await store.setClarifyTimeout(120);
      expect(store.clarifyTimeout).toBe(120);

      // Now reject and verify it reverts to the previous value, not 60 and not the default
      vi.mocked(invoke).mockRejectedValueOnce(new Error("config read-only"));
      await store.setClarifyTimeout(60);
      expect(store.clarifyTimeout).toBe(120);
    });

    it("does not write to localStorage", async () => {
      // 后端持久化到 config.toml；第二份副本只会和实际行为不一致
      const store = useSettingsStore();
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockResolvedValueOnce(60);
      await store.setClarifyTimeout(60);
      expect(localStorage.getItem("clarifyTimeout")).toBeNull();
    });
  });

  describe("setIdleSound", () => {
    it("updates the ref value", () => {
      const store = useSettingsStore();
      store.setIdleSound("Frog");
      expect(store.idleSound).toBe("Frog");
    });

    it("persists to localStorage", () => {
      const store = useSettingsStore();
      store.setIdleSound("Pop");
      expect(localStorage.getItem("idleSound")).toBe("Pop");
    });
  });

  describe("setPermissionSound", () => {
    it("updates the ref value", () => {
      const store = useSettingsStore();
      store.setPermissionSound("Tink");
      expect(store.permissionSound).toBe("Tink");
    });

    it("persists to localStorage", () => {
      const store = useSettingsStore();
      store.setPermissionSound("Blow");
      expect(localStorage.getItem("permissionSound")).toBe("Blow");
    });
  });

  describe("setFloatingIcon", () => {
    it("updates the ref value", () => {
      const store = useSettingsStore();
      store.setFloatingIcon("cat" as FloatingIcon);
      expect(store.floatingIcon).toBe("cat");
    });

    it("persists to localStorage", () => {
      const store = useSettingsStore();
      store.setFloatingIcon("sun" as FloatingIcon);
      expect(localStorage.getItem("floatingIcon")).toBe("sun");
    });
  });

  describe("localStorage persistence", () => {
    it("restores idleSound from localStorage on new store creation", () => {
      localStorage.setItem("idleSound", "Sosumi");
      setActivePinia(createPinia());
      const store = useSettingsStore();
      expect(store.idleSound).toBe("Sosumi");
    });

    it("restores permissionSound from localStorage on new store creation", () => {
      localStorage.setItem("permissionSound", "Submarine");
      setActivePinia(createPinia());
      const store = useSettingsStore();
      expect(store.permissionSound).toBe("Submarine");
    });

    it("restores floatingIcon from localStorage on new store creation", () => {
      localStorage.setItem("floatingIcon", "angry");
      setActivePinia(createPinia());
      const store = useSettingsStore();
      expect(store.floatingIcon).toBe("angry");
    });
  });

  describe("loadAvailableSounds", () => {
    it("loads sounds from backend", async () => {
      const store = useSettingsStore();
      await store.loadAvailableSounds();
      expect(store.soundsLoaded).toBe(true);
      expect(store.availableSounds.length).toBe(13);
      expect(store.availableSounds).toContainEqual({ name: "Glass", extension: "aiff" });
      expect(store.availableSounds).toContainEqual({ name: "Hero", extension: "aiff" });
    });

    it("is idempotent (only loads once)", async () => {
      const store = useSettingsStore();
      await store.loadAvailableSounds();
      const first = store.availableSounds;
      await store.loadAvailableSounds();
      // Should not double-load
      expect(store.availableSounds).toBe(first);
    });
  });
});