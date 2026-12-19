/**
 * Remote development was removed from this Git client. The window is always local:
 * the remote state below stays empty and nothing is routed to a remote host.
 */
import type { RemoteProgress, RemoteProject, RemoteSession, RemoteStage, RemoteTarget } from "./ipc";
import { create } from "zustand";
import { useProject, basename } from "./project";
import { usePlatform } from "./platformInfo";

interface RemoteState {
  session: RemoteSession | null;
  lost: string | null;
  takenOver: boolean;
  reconnecting: boolean;
}

export const useRemote = create<RemoteState>(() => ({
  session: null,
  lost: null,
  takenOver: false,
  reconnecting: false,
}));

export function enableRemote(_session: RemoteSession) {}
export function disableRemote() {
  useRemote.setState({ session: null, lost: null, takenOver: false, reconnecting: false });
}
export function isRemoteWindow(): boolean {
  return false;
}
export function isRemoteRoot(_path: string): boolean {
  return false;
}
export function hostOs(): string {
  return usePlatform.getState().os;
}
export async function restoreRemote(): Promise<RemoteSession | null> {
  return null;
}
export const useRemoteProgress = create<{ progress: RemoteProgress | null; location: string | null }>(() => ({
  progress: null,
  location: null,
}));
export function remoteStageLabel(_stage: RemoteStage): string {
  return "";
}
export function onRemoteConnectCancel(_listener: () => void): () => void {
  return () => {};
}
export function cancelRemoteConnect(): void {}
export async function connectRemote(_target: RemoteTarget, _path: string): Promise<RemoteProject> {
  throw new Error("Remote development is not available in this build");
}
export async function reconnectRemote(): Promise<void> {}
export function takeTransportSwitchSource(): string | null {
  return null;
}
export async function disconnectRemote() {}
export async function stopRemoteBackend() {}
export async function shutdownRemoteBackend() {}
export function openingDisplayName(path: string): string {
  const raw = path.replace(/\/+$/, "");
  return basename(raw) || raw || path;
}
export function openingDisplayPath(path: string): string {
  return path;
}
export function targetName(_target: RemoteTarget): string {
  return "";
}
export function sameTarget(_a: RemoteTarget, _b: RemoteTarget): boolean {
  return false;
}
export function remoteLocation(_target: RemoteTarget, path: string): string {
  return path;
}
export function parseRemoteLocation(_location: string): { target: RemoteTarget; path: string } | null {
  return null;
}
export async function resolveRemoteLocation(_location: string): Promise<{ target: RemoteTarget; path: string } | null> {
  return null;
}
export function projectLocation(root: string | null | undefined): string | null {
  return root ?? null;
}
export interface RecentRemote {
  target: RemoteTarget;
  path: string;
  name: string;
  host: string;
  openedAtMs: number;
}
export function initializeRemoteTrustMigration() {}
export function recentRemotes(): RecentRemote[] {
  return [];
}
export function syncRemoteRecentMenu() {}
export function rememberRemote(_entry: RecentRemote) {}
export function forgetRemote(_target: RemoteTarget, _path: string) {}

// Keep the project subscription shape for callers that expect it.
useProject.subscribe(() => {});
