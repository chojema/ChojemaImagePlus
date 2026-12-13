import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import icon from "../src-tauri/icons/128x128@2x.png";
import { $, showToast } from "./common";
import { isKorean, t } from "./i18n";

interface Available {
  version: string;
  notes: string | null;
  notes_ko: string | null;
}

/** The About window: version, updates, copyright, and links to the project pages. */
export class AboutDialog {
  private readonly root = $("about");

  private readonly button = $<HTMLButtonElement>("update-button");
  private readonly status = $("update-status");
  private readonly notes = $("update-notes");
  private readonly progress = $<HTMLProgressElement>("update-progress");
  private available: Available | null = null;
  private busy = false;

  /** `leave` settles unsaved changes; false means the user wants to stay. */
  constructor(private readonly leave: () => Promise<boolean>) {
    $<HTMLImageElement>("about-icon").src = icon;
    $("about-description").textContent = t.aboutDescription;
    $("about-license").textContent = t.aboutLicense;
    $("about-close").textContent = t.close;
    for (const el of this.root.querySelectorAll<HTMLElement>("[data-t]")) {
      el.textContent = String((t as Record<string, unknown>)[el.dataset.t!] ?? "");
    }
    for (const button of this.root.querySelectorAll<HTMLButtonElement>("[data-link]")) {
      button.title = button.dataset.link!;
      button.addEventListener("click", () => void invoke("open_link", { url: button.dataset.link }));
    }
    this.button.textContent = t.updateCheck;
    $("update-page").textContent = t.updatePage;
    this.button.addEventListener("click", () => void (this.available ? this.install() : this.check()));
    void listen<number>("update-progress", (e) => {
      this.progress.value = e.payload;
      this.status.textContent = e.payload < 100 ? t.updateDownloading(e.payload) : t.updateInstalling;
    });
    $("about-close").addEventListener("click", () => this.close());
    this.root.addEventListener("pointerdown", (e) => {
      if (e.target === this.root) this.close();
    });
    this.root.addEventListener("keydown", (e) => {
      e.stopPropagation();
      if (e.key === "Escape") this.close();
    });
    void getVersion().then((v) => ($("about-version").textContent = t.aboutVersion(v)));
    void invoke("set_about_label", { label: t.aboutMenu });
    void listen("show-about", () => this.open());
  }

  get isOpen(): boolean {
    return !this.root.hidden;
  }

  open(): void {
    this.root.hidden = false;
    $("about-close").focus();
  }

  close(): void {
    if (!this.busy) this.root.hidden = true;
  }

  /** Looks for a new version. A quiet check only speaks up when there is one. */
  async check(quiet = false): Promise<void> {
    if (this.busy || this.button.disabled) return;
    this.button.disabled = true;
    this.status.textContent = t.updateChecking;
    $("update-page").hidden = true;
    try {
      this.available = await invoke<Available | null>("update_check");
      const found = this.available;
      this.status.textContent = found ? t.updateFound(found.version) : t.updateNone;
      this.notes.textContent = (isKorean ? found?.notes_ko : null) ?? found?.notes ?? "";
      this.notes.hidden = !this.notes.textContent;
      this.button.textContent = found ? t.updateInstall : t.updateCheck;
      $("about-button").classList.toggle("has-update", !!found);
      if (quiet && found && !this.isOpen) showToast(t.updateToast(found.version), 6000);
    } catch {
      this.status.textContent = quiet ? "" : t.updateCheckFailed;
      $("update-page").hidden = quiet;
    } finally {
      this.button.disabled = false;
    }
  }

  private async install(): Promise<void> {
    if (this.busy) return;
    if (!$("progress").hidden) {
      this.status.textContent = t.updateBusy;
      return;
    }
    // The question about unsaved changes opens below this window.
    this.close();
    if (!(await this.leave())) return;
    this.open();
    this.busy = true;
    const close = $<HTMLButtonElement>("about-close");
    this.button.disabled = close.disabled = true;
    $("update-page").hidden = true;
    this.progress.value = 0;
    this.progress.hidden = false;
    this.status.textContent = t.updateDownloading(0);
    try {
      // Ends with the app restarting, so the window stays busy on success.
      await invoke("update_install");
    } catch {
      this.busy = false;
      this.button.disabled = close.disabled = false;
      this.progress.hidden = true;
      this.status.textContent = t.updateFailed;
      $("update-page").hidden = false;
    }
  }
}
