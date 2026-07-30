import { describe, it, expect, beforeEach, vi } from "vitest";
import { mount } from "@vue/test-utils";
import { setActivePinia, createPinia } from "pinia";
import { invoke } from "@tauri-apps/api/core";
import SettingsWindow from "../SettingsWindow.vue";
import type { SoundInfo } from "../../stores/settings";

const mockSounds: SoundInfo[] = [
  "Glass", "Hero", "Blow", "Bottle", "Frog", "Funk",
  "Morse", "Ping", "Pop", "Purr", "Sosumi", "Submarine", "Tink",
].map((name) => ({ name, extension: "aiff" }));

// Mock Tauri APIs
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ close: vi.fn() }),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn((cmd: string, args?: any) => {
    if (cmd === "list_available_sounds") return Promise.resolve(mockSounds);
    if (cmd === "get_config_path") return Promise.resolve("/fake/config.toml");
    if (cmd === "read_config_file") return Promise.resolve("");
    if (cmd === "get_clarify_timeout") return Promise.resolve(590);
    // 后端会把越界值钳进 30–590 再回传，mock 必须照做，否则测不出"显示值与
    // 实际生效值不一致"这类问题。
    if (cmd === "set_clarify_timeout") {
      return Promise.resolve(Math.min(590, Math.max(30, args?.secs ?? 590)));
    }
    return Promise.resolve("");
  }),
}));

vi.mock("@tauri-apps/api/event", () => ({
  emit: vi.fn().mockResolvedValue(undefined),
  listen: vi.fn().mockResolvedValue(() => {}),
}));

describe("SettingsWindow — Sound Tab", () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
  });

  function mountComponent() {
    return mount(SettingsWindow, {
      global: {
        stubs: {
          FloatingIconView: true,
        },
      },
    });
  }

  it("renders the Sound nav item", () => {
    const wrapper = mountComponent();
    const navItems = wrapper.findAll(".nav-item");
    const soundNav = navItems.find((n) => n.text().trim() === "Sound");
    expect(soundNav).toBeTruthy();
  });

  it("shows sound tab content when Sound nav is clicked", async () => {
    const wrapper = mountComponent();
    const navItems = wrapper.findAll(".nav-item");
    const soundNav = navItems.find((n) => n.text().trim() === "Sound");
    expect(soundNav).toBeTruthy();
    await soundNav!.trigger("click");
    expect(wrapper.find("h3").text()).toBe("Notification Sounds");
  });

  it("displays Task Complete (Idle) label", async () => {
    const wrapper = mountComponent();
    const navItems = wrapper.findAll(".nav-item");
    const soundNav = navItems.find((n) => n.text().trim() === "Sound");
    await soundNav!.trigger("click");
    const labels = wrapper.findAll(".sound-label");
    expect(labels[0].text()).toBe("Task Complete (Idle)");
  });

  it("displays Permission Request label", async () => {
    const wrapper = mountComponent();
    const navItems = wrapper.findAll(".nav-item");
    const soundNav = navItems.find((n) => n.text().trim() === "Sound");
    await soundNav!.trigger("click");
    const labels = wrapper.findAll(".sound-label");
    expect(labels[1].text()).toBe("Permission Request");
  });

  it("renders sound chips from availableSounds", async () => {
    const wrapper = mountComponent();
    const navItems = wrapper.findAll(".nav-item");
    const soundNav = navItems.find((n) => n.text().trim() === "Sound");
    await soundNav!.trigger("click");
    // Wait for async loadAvailableSounds
    await wrapper.vm.$nextTick();
    await new Promise((r) => setTimeout(r, 10));
    const soundGrids = wrapper.findAll(".sound-grid");
    expect(soundGrids).toHaveLength(2);
    expect(soundGrids[0].findAll(".sound-chip").length).toBe(mockSounds.length);
    expect(soundGrids[1].findAll(".sound-chip").length).toBe(mockSounds.length);
  });

  it("highlights active idle sound chip", async () => {
    const wrapper = mountComponent();
    const navItems = wrapper.findAll(".nav-item");
    const soundNav = navItems.find((n) => n.text().trim() === "Sound");
    await soundNav!.trigger("click");
    await wrapper.vm.$nextTick();
    await new Promise((r) => setTimeout(r, 10));
    const soundGrids = wrapper.findAll(".sound-grid");
    const idleChips = soundGrids[0].findAll(".sound-chip");
    const glassChip = idleChips.find((c) => c.text().trim() === "Glass");
    expect(glassChip).toBeTruthy();
    expect(glassChip!.classes()).toContain("active");
  });

  it("highlights active permission sound chip", async () => {
    const wrapper = mountComponent();
    const navItems = wrapper.findAll(".nav-item");
    const soundNav = navItems.find((n) => n.text().trim() === "Sound");
    await soundNav!.trigger("click");
    await wrapper.vm.$nextTick();
    await new Promise((r) => setTimeout(r, 10));
    const soundGrids = wrapper.findAll(".sound-grid");
    const permChips = soundGrids[1].findAll(".sound-chip");
    const heroChip = permChips.find((c) => c.text().trim() === "Hero");
    expect(heroChip).toBeTruthy();
    expect(heroChip!.classes()).toContain("active");
  });

  it("updates active chip on click", async () => {
    const wrapper = mountComponent();
    const navItems = wrapper.findAll(".nav-item");
    const soundNav = navItems.find((n) => n.text().trim() === "Sound");
    await soundNav!.trigger("click");
    await wrapper.vm.$nextTick();
    await new Promise((r) => setTimeout(r, 10));
    const soundGrids = wrapper.findAll(".sound-grid");
    const idleChips = soundGrids[0].findAll(".sound-chip");
    const frogChip = idleChips.find((c) => c.text().trim() === "Frog");
    expect(frogChip).toBeTruthy();
    await frogChip!.trigger("click");
    expect(frogChip!.classes()).toContain("active");
    const glassChip = idleChips.find((c) => c.text().trim() === "Glass");
    expect(glassChip!.classes()).not.toContain("active");
  });

  it("calls play_sound invoke on sound chip click (preview)", async () => {
    const wrapper = mountComponent();
    const navItems = wrapper.findAll(".nav-item");
    const soundNav = navItems.find((n) => n.text().trim() === "Sound");
    await soundNav!.trigger("click");
    await wrapper.vm.$nextTick();
    await new Promise((r) => setTimeout(r, 10));
    vi.mocked(invoke).mockClear();
    const soundGrids = wrapper.findAll(".sound-grid");
    const idleChips = soundGrids[0].findAll(".sound-chip");
    const popChip = idleChips.find((c) => c.text().trim() === "Pop");
    await popChip!.trigger("click");
    expect(invoke).toHaveBeenCalledWith("play_sound", { name: "Pop" });
  });
});

describe("SettingsWindow — Function Tab", () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
  });

  function mountComponent() {
    return mount(SettingsWindow, {
      global: { stubs: { FloatingIconView: true } },
    });
  }

  async function openFunctionTab() {
    const wrapper = mountComponent();
    const nav = wrapper.findAll(".nav-item").find((n) => n.text().trim() === "Function");
    expect(nav).toBeTruthy();
    await nav!.trigger("click");
    return wrapper;
  }

  it("renders the clarify timeout input with the backend's range", async () => {
    const wrapper = await openFunctionTab();
    const input = wrapper.find('input[data-test="clarify-timeout"]');
    expect(input.exists()).toBe(true);
    expect(input.attributes("type")).toBe("number");
    expect(input.attributes("min")).toBe("30");
    expect(input.attributes("max")).toBe("590");
  });

  it("shows the current timeout value", async () => {
    const wrapper = await openFunctionTab();
    const input = wrapper.find('input[data-test="clarify-timeout"]');
    expect((input.element as HTMLInputElement).value).toBe("590");
  });

  it("pushes the edited value to the backend on change", async () => {
    const wrapper = await openFunctionTab();
    vi.mocked(invoke).mockClear();
    const input = wrapper.find('input[data-test="clarify-timeout"]');
    await input.setValue("120");
    await input.trigger("change");
    expect(invoke).toHaveBeenCalledWith("set_clarify_timeout", { secs: 120 });
  });

  it("shows the clamped value even when it equals what the store already held", async () => {
    // 后端把 9999 钳到 590，而 store 本来就是 590 —— Vue 没有变化可 patch，
    // 输入框会一直显示 9999，用户读到的等待时间比实际生效的更长。
    const wrapper = await openFunctionTab();
    // 先让 onMounted 的异步加载全部落定，避免它带来的重渲染顺手把输入框刷回去，
    // 掩盖这里要验证的问题。
    await new Promise((r) => setTimeout(r, 20));
    await wrapper.vm.$nextTick();

    const input = wrapper.find('input[data-test="clarify-timeout"]');
    await input.setValue("9999");
    await input.trigger("change");
    await new Promise((r) => setTimeout(r, 20));
    await wrapper.vm.$nextTick();

    expect((input.element as HTMLInputElement).value).toBe("590");
  });

  it("warns that a timeout auto-approves the request", async () => {
    // 超时等同延迟生效的 auto-approve，文案必须写明会执行命令和写文件
    const wrapper = await openFunctionTab();
    const text = wrapper.text();
    expect(text).toContain("默认放行");
    expect(text).toContain("命令执行");
  });
});