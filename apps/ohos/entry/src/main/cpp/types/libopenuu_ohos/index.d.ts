export interface MobileViewportSpec {
  enabled: boolean;
  canvasWidthPt: number;
  canvasHeightPt: number;
  devicePixelRatio: number;
  preferredBaseWidth: number;
  deviceKind: string;
  targetWindowId: number;
  fontZoomDelta: number;
  hasDefaultZoomOverride: boolean;
  defaultZoomSteps: number;
  heightOverflowPolicy: number;
  deferRestoreUntilDisconnect: boolean;
  hasDisconnectGraceOverride: boolean;
  disconnectGraceSecs: number;
  forceRestoreAll: boolean;
}

export function initRuntime(configDir: string, cacheDir: string, deviceName: string): boolean;
export function destroyRuntime(): void;
export function setEventCallback(cb: (kind: string, payload: string) => void): void;

export function getCoreVersion(): string;
export function getIdentityJson(): string;
export function setTailscaleMode(mode: number): number;
export function setWanConfigJson(wanJson: string): number;
export function removeTrustedPeer(deviceId: string): number;

export function startDiscovery(): number;
export function listPeersJson(): string;

export function connectSmart(target: string, defaultPort: number, pin: string): number;
export function disconnect(): void;
export function notifyNetworkChange(): void;

export function probeDevicesOnline(queriesJson: string): number;
export function diagnoseTarget(target: string, defaultPort: number, pin: string): number;
export function diagnoseActiveSession(): number;
export function cancelDiagnosis(): void;
export function checkUpdate(channel: string): number;

export function requestAppList(includeInstalled: boolean): number;
export function startRemoteSession(bundleId: string, windowId: number): number;
export function stopRemoteSession(windowId: number): number;
export function sendAppAction(action: number, bundleId: string, pid: number, windowId: number): number;

export function attachWindowSurface(windowId: number, surfaceId: string): boolean;
export function detachWindowSurface(windowId: number, surfaceId: string): void;
export function clearAllDecoders(): void;
export function getVideoStatsJson(windowId: number): string;
export function requestKeyframe(windowId: number): number;

export function sendStreamQuality(
  mode: number,
  maxLongEdge: number,
  maxFps: number,
  maxBitrateKbps: number,
  preferHevc: boolean,
  hevcUnsupported: boolean
): number;

export function sendAudioControl(enabled: boolean, muteHost: boolean): number;
export function setLocalAudioMuted(muted: boolean): void;

export function sendMouseEvent(
  windowId: number,
  x: number,
  y: number,
  eventType: number,
  button: number,
  clickCount: number,
  modifiers: number
): number;

export function sendScrollEventPhased(
  windowId: number,
  x: number,
  y: number,
  deltaX: number,
  deltaY: number,
  isContinuous: boolean,
  modifiers: number,
  scrollPhase: number,
  momentumPhase: number
): number;

export function sendKeyEvent(
  windowId: number,
  keyCode: number,
  isDown: boolean,
  isRepeat: boolean,
  modifiers: number
): number;

export function sendTextCommit(windowId: number, text: string): number;
export function sendResizeWindow(windowId: number, width: number, height: number): number;
export function sendMobileViewport(spec: MobileViewportSpec): number;
export function sendHostScreenPowerReq(screenOff: boolean): number;

export function sendClipboardText(contentHash: string, text: string): number;
export function sendClipboardImage(contentHash: string, mimeType: string, imageBytes: Uint8Array): number;

export function sendFileBlob(
  windowId: number,
  x: number,
  y: number,
  blobId: string,
  filename: string,
  localPath: string
): number;
export function cancelFileBlob(blobId: string): number;
