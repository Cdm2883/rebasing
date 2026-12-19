/** Download to… in a remote project: copies the selected remote files and folders to this machine. */
import { Channel } from "@tauri-apps/api/core";
import type { DownloadProgress } from "@/bindings";
import { open } from "@/platform/dialog";
import { tx } from "@/platform/i18n";
import { call, commands, isCancelled, nextRequestId } from "@/platform/ipc";
import { isRemoteWindow } from "@/platform/remote";
import { invokeLocal } from "@/platform/tauriCore";
import { notifications } from "@/workbench/contributions";
import { upsertTask } from "@/workbench/tasks";
import { isInside, nameOf } from "./paths";

/** Download to a local machine is only meaningful for remote projects, which were removed. */
export const canDownload = () => false;
export async function downloadTo(_paths: readonly string[]) {}
