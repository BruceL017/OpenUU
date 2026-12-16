import { common } from '@kit.AbilityKit';
import { unifiedDataChannel } from '@kit.ArkData';
import { dragController } from '@kit.ArkUI';
import { fileUri } from '@kit.CoreFileKit';
import * as OpenUUNative from '../service/NativeBridge';

import {
  CG_KEY_ESCAPE,
  CG_KEY_W,
  WIRE_MOD_CMD,
  WIRE_MOD_CTRL
} from '../common/KeyCodeMap';
import { RemoteSurfaceCanvas } from '../components/RemoteSurfaceCanvas';
import { tr } from '../common/I18n';
import { FULL_DESKTOP_WINDOW_ID, QUALITY_LOCKED, QUALITY_MODES, qualityKey, WindowTopologyItem } from '../model/Models';
import { SessionStore } from '../service/SessionStore';

interface VideoStatsWire {
  rx_packets?: number;
  decoded_frames?: number;
  surface?: boolean;
  decoder?: boolean;
  err?: string;
}

@Entry({ useSharedStorage: true })
@Component
struct RemoteWindowPage {
  @LocalStorageProp('remoteWindowId') windowId: number = FULL_DESKTOP_WINDOW_ID;
  @LocalStorageProp('remoteWindowTitle') windowTitle: string = 'OpenUU Remote Window';
  @StorageLink('openuu_rev') @Watch('syncState') rev: number = 1;

  @State private displayTitle: string = 'OpenUU Remote Window';
  @State private logicalW: number = 1280;
  @State private logicalH: number = 800;
  @State private pageW: number = 1280;
  @State private pageH: number = 800;
  @State private qualityMode: number = 0;
  @State private prefLang: string = 'auto';
  @State private audioEnabled: boolean = true;
  @State private decodedFrames: number = 0;
  @State private diagLine: string = '';
  @State private capsuleTucked: boolean = false;
  @State private isTouchDevice: boolean = false;
  @State private showSoftKeyboardBar: boolean = false;
  @State private childPopovers: Array<WindowTopologyItem> = [];
  @State private pendingDragOutPath: string = '';
  @State private pendingDragOutName: string = '';
  private lastHandledDragOutSeq: number = 0;
  private statsPollTimerId: number = -1;

  aboutToAppear(): void {
    this.syncState();
    this.statsPollTimerId = setInterval(() => {
      if (this.decodedFrames > 0) {
        clearInterval(this.statsPollTimerId);
        this.statsPollTimerId = -1;
        return;
      }
      const raw = OpenUUNative.getVideoStatsJson(this.windowId);
      if (raw.length > 0) {
        try {
          const st = JSON.parse(raw) as VideoStatsWire;
          const df = st.decoded_frames ?? 0;
          const rx = st.rx_packets ?? 0;
          if (df > 0) {
            this.decodedFrames = df;
            return;
          }
          const store = SessionStore.getInstance();
          const routeMode = store.linkTransport === 'tailscale_system' ? 'Tailscale' : store.linkMode;
          const link = routeMode.length > 0 ? `${routeMode} ${store.rttMs}ms` : store.statusText;
          const errPart = (st.err && st.err.length > 0) ? ` · ${st.err}` : '';
          this.diagLine = `收包 ${rx} · 解码 ${df} · Surface:${st.surface ? 'OK' : 'NO'} · ${link}${errPart}`;
        } catch (_) {
          // Ignore
        }
      }
    }, 600);
  }

  aboutToDisappear(): void {
    if (this.statsPollTimerId !== -1) {
      clearInterval(this.statsPollTimerId);
      this.statsPollTimerId = -1;
    }
  }

  private syncState(): void {
    const store = SessionStore.getInstance();
    const win = store.getActiveWindow(this.windowId);
    this.displayTitle = (win !== null && win.title.length > 0) ? win.title : this.windowTitle;
    this.logicalW = win !== null ? win.logicalW : 1280;
    this.logicalH = win !== null ? win.logicalH : 800;
    this.decodedFrames = win !== null ? win.decodedFrames : 0;
    this.qualityMode = store.prefs.qualityMode;
    this.prefLang = store.prefs.language;
    this.audioEnabled = store.prefs.audioEnabled;
    this.isTouchDevice = store.isTouchDevice();
    this.childPopovers = store.getChildPopoversForWindow(this.windowId);
    this.pendingDragOutPath = store.pendingDragOutPath;
    this.pendingDragOutName = store.pendingDragOutName;

    if (store.pendingDragOutSeq > this.lastHandledDragOutSeq && store.pendingDragOutPath.length > 0) {
      this.lastHandledDragOutSeq = store.pendingDragOutSeq;
      this.triggerNativeLocalDragOut(store.pendingDragOutPath, store.pendingDragOutName);
    }
  }

  private isFullDesktop(): boolean {
    return this.windowId === FULL_DESKTOP_WINDOW_ID;
  }

  private selectQualityMode(mode: number): void {
    const store = SessionStore.getInstance();
    store.prefs.qualityMode = mode;
    store.savePreferences();
    store.applyStreamAndAudioPreferences();
  }

  private toggleAudioMute(): void {
    const store = SessionStore.getInstance();
    store.prefs.audioEnabled = !store.prefs.audioEnabled;
    store.savePreferences();
    store.applyStreamAndAudioPreferences();
  }

  private closeRemoteAppWindow(): void {
    if (this.isFullDesktop()) {
      return;
    }
    const store = SessionStore.getInstance();
    const mods = store.peerIsMacOs() ? WIRE_MOD_CMD : WIRE_MOD_CTRL;
    OpenUUNative.sendKeyEvent(this.windowId, CG_KEY_W, true, false, mods);
    OpenUUNative.sendKeyEvent(this.windowId, CG_KEY_W, false, false, mods);
  }

  private startDragWindow(): void {
    SessionStore.getInstance().startMovingIndependentWindow(this.windowId);
  }

  private parentScale(): number {
    const rw = Math.max(16, this.logicalW);
    const rh = Math.max(16, this.logicalH);
    const cw = Math.max(16, this.pageW);
    const ch = Math.max(16, this.pageH);
    const aspect = rw / rh;
    if (cw / ch > aspect) {
      return ch / rh;
    }
    return cw / rw;
  }

  private popoverRectX(tw: WindowTopologyItem): number {
    const s = this.parentScale();
    const fittedW = this.logicalW * s;
    const offsetX = Math.max(0, (this.pageW - fittedW) * 0.5);
    const w = Math.min(this.pageW - 8, Math.max(40, tw.width * s));
    const rawX = offsetX + tw.rel_x * s;
    return Math.max(4, Math.min(this.pageW - w - 4, rawX));
  }

  private popoverRectY(tw: WindowTopologyItem): number {
    const s = this.parentScale();
    const fittedH = this.logicalH * s;
    const offsetY = Math.max(0, (this.pageH - fittedH) * 0.5);
    const h = Math.min(this.pageH - 8, Math.max(40, tw.height * s));
    const rawY = offsetY + tw.rel_y * s;
    return Math.max(4, Math.min(this.pageH - h - 4, rawY));
  }

  private popoverRectW(tw: WindowTopologyItem): number {
    const s = this.parentScale();
    return Math.min(this.pageW - 8, Math.max(40, tw.width * s));
  }

  private popoverRectH(tw: WindowTopologyItem): number {
    const s = this.parentScale();
    return Math.min(this.pageH - 8, Math.max(40, tw.height * s));
  }

  @Builder
  private QualityDropdownMenu() {
    Menu() {
      ForEach(QUALITY_MODES, (mode: number) => {
        MenuItem({
          content: tr(this.prefLang, qualityKey(mode)),
          labelInfo: tr(this.prefLang, qualityKey(mode) + '.detail')
        })
          .selected(this.qualityMode === mode)
          .selectIcon(true)
          .onClick(() => {
            this.selectQualityMode(mode);
          })
      }, (mode: number) => mode.toString())
    }
  }

  @Builder
  private DragFilePreviewBuilder() {
    Row({ space: 7 }) {
      SymbolGlyph($r('sys.symbol.doc_plaintext_fill'))
        .fontSize(15)
        .fontColor(['#60A5FA'])
      Text(this.pendingDragOutName.length > 0 ? this.pendingDragOutName : '远端文件')
        .fontSize(12)
        .fontWeight(FontWeight.Medium)
        .fontColor('#FFFFFF')
        .maxLines(1)
        .textOverflow({ overflow: TextOverflow.Ellipsis })
        .constraintSize({ maxWidth: 180 })
    }
    .height(32)
    .padding({ left: 10, right: 12 })
    .backgroundColor('rgba(30, 30, 34, 0.86)')
    .borderRadius(16)
    .border({ width: 0.5, color: 'rgba(255, 255, 255, 0.22)' })
  }

  @Builder
  private HudSeparator() {
    Column()
      .width(0.5)
      .height(14)
      .backgroundColor('rgba(255, 255, 255, 0.16)')
  }

  private triggerNativeLocalDragOut(localPath: string, _filename: string): void {
    // 1. Safely cancel the remote Host-side drag (matches macOS ProxyWindowController: Esc + mouseUp at (12, 12))
    OpenUUNative.sendMouseEvent(this.windowId, 12, 12, 3, 0, 0, 0);
    OpenUUNative.sendKeyEvent(this.windowId, CG_KEY_ESCAPE, true, false, 0);
    OpenUUNative.sendKeyEvent(this.windowId, CG_KEY_ESCAPE, false, false, 0);
    setTimeout(() => {
      OpenUUNative.sendMouseEvent(this.windowId, 12, 12, 2, 0, 0, 0);
    }, 45);

    // 2. Initiate HarmonyOS PC native drag session with the received file URI so it can drop onto Desktop/Files
    try {
      const fileRec = new unifiedDataChannel.File();
      fileRec.uri = fileUri.getUriFromPath(localPath);
      const uData = new unifiedDataChannel.UnifiedData(fileRec);
      const dragInfo: dragController.DragInfo = {
        pointerId: 0,
        data: uData,
        extraParams: ''
      };
      this.getUIContext().getDragController().executeDrag(
        () => {
          this.DragFilePreviewBuilder();
        },
        dragInfo
      ).catch(() => {
        // Fallback: user can click the bottom-right Save pill if pointer was already released
      });
    } catch (_) {
      // Fallback Save pill remains visible
    }
  }

  @Builder
  private FloatingCapsuleBar() {
    if (this.capsuleTucked) {
      // Tucked top-edge compact capsule (matches macOS dock-toggle collapsed state)
      Row({ space: 6 }) {
        Text(this.displayTitle)
          .fontSize(10.5)
          .fontWeight(FontWeight.Medium)
          .fontColor('rgba(255, 255, 255, 0.86)')
          .maxLines(1)
          .textOverflow({ overflow: TextOverflow.Ellipsis })
          .constraintSize({ maxWidth: 140 })

        SymbolGlyph($r('sys.symbol.chevron_down'))
          .fontSize(10)
          .fontWeight(FontWeight.Medium)
          .fontColor(['rgba(255, 255, 255, 0.70)'])
      }
      .height(22)
      .padding({ left: 11, right: 10 })
      .margin({ top: 4 })
      .backgroundColor('rgba(30, 30, 34, 0.58)')
      .backdropBlur(24)
      .borderRadius(11)
      .border({ width: 0.5, color: 'rgba(255, 255, 255, 0.20)' })
      .shadow({ radius: 12, color: 'rgba(0, 0, 0, 0.32)', offsetY: 3 })
      .zIndex(50)
      .onMouse((ev: MouseEvent) => {
        if (ev.action === MouseAction.Press && ev.button === MouseButton.Left) {
          this.startDragWindow();
        }
      })
      .onClick(() => {
        this.capsuleTucked = false;
      })
    } else {
      // 1:1 macOS HoverTitlebarView capsule pill
      Row({ space: 4 }) {
        // Left: Close Remote Window (hidden on Full Desktop, matches macOS)
        if (!this.isFullDesktop()) {
          Button('关闭远端', { type: ButtonType.Capsule })
            .height(22)
            .fontSize(11)
            .fontWeight(FontWeight.Medium)
            .fontColor('#FF7A72')
            .backgroundColor(Color.Transparent)
            .padding({ left: 8, right: 8 })
            .onClick(() => {
              this.closeRemoteAppWindow();
            })

          this.HudSeparator()
        }

        // Center: Draggable window title (drag to move borderless window)
        Row() {
          Text(this.displayTitle)
            .fontSize(11.5)
            .fontWeight(FontWeight.Medium)
            .fontColor('rgba(255, 255, 255, 0.92)')
            .maxLines(1)
            .textOverflow({ overflow: TextOverflow.Ellipsis })
            .textAlign(TextAlign.Center)
            .constraintSize({ minWidth: 80, maxWidth: 220 })
        }
        .height(22)
        .padding({ left: 8, right: 8 })
        .onMouse((ev: MouseEvent) => {
          if (ev.action === MouseAction.Press && ev.button === MouseButton.Left) {
            this.startDragWindow();
          }
        })
        .onTouch((ev: TouchEvent) => {
          if (ev.type === TouchType.Down && ev.source !== SourceType.Mouse) {
            this.startDragWindow();
          }
        })

        this.HudSeparator()

        // Up/Down dock toggle button (matches macOS chevron.up.2 / chevron.down.2)
        Button({ type: ButtonType.Circle }) {
          SymbolGlyph($r('sys.symbol.chevron_up'))
            .fontSize(11)
            .fontWeight(FontWeight.Medium)
            .fontColor(['rgba(255, 255, 255, 0.72)'])
        }
        .width(22)
        .height(22)
        .backgroundColor(Color.Transparent)
        .onClick(() => {
          this.capsuleTucked = true;
        })

        // Quality dropdown menu (matches macOS handleQualityMenu NSMenu)
        Button({ type: ButtonType.Capsule }) {
          Row({ space: 4 }) {
            Text(tr(this.prefLang, qualityKey(this.qualityMode)))
              .fontSize(11)
              .fontWeight(FontWeight.Medium)
              .fontColor(this.qualityMode === 1 || this.qualityMode === QUALITY_LOCKED ? '#7DB8FF' : 'rgba(255, 255, 255, 0.92)')
            SymbolGlyph($r('sys.symbol.chevron_down'))
              .fontSize(9)
              .fontWeight(FontWeight.Bold)
              .fontColor(['rgba(255, 255, 255, 0.60)'])
          }
        }
        .height(22)
        .padding({ left: 10, right: 8 })
        .backgroundColor('rgba(255, 255, 255, 0.10)')
        .border({ width: 0.5, color: 'rgba(255, 255, 255, 0.16)' })
        .bindMenu(this.QualityDropdownMenu())

        if (this.isTouchDevice) {
          Button({ type: ButtonType.Circle }) {
            SymbolGlyph($r('sys.symbol.keyboard'))
              .fontSize(12)
              .fontColor([this.showSoftKeyboardBar ? '#7DB8FF' : 'rgba(255, 255, 255, 0.80)'])
          }
          .width(24)
          .height(22)
          .backgroundColor(this.showSoftKeyboardBar ? 'rgba(0, 122, 255, 0.28)' : Color.Transparent)
          .onClick(() => {
            this.showSoftKeyboardBar = !this.showSoftKeyboardBar;
          })
        }

        Button({ type: ButtonType.Circle }) {
          if (this.audioEnabled) {
            SymbolGlyph($r('sys.symbol.speaker_wave_2_fill'))
              .fontSize(12)
              .fontColor(['#34D399'])
          } else {
            SymbolGlyph($r('sys.symbol.speaker_slash_fill'))
              .fontSize(12)
              .fontColor(['rgba(255, 255, 255, 0.55)'])
          }
        }
        .width(24)
        .height(22)
        .backgroundColor(Color.Transparent)
        .onClick(() => {
          this.toggleAudioMute();
        })

        this.HudSeparator()

        Button(this.isFullDesktop() ? '退出' : '关闭', { type: ButtonType.Capsule })
          .height(22)
          .fontSize(11)
          .fontWeight(FontWeight.Medium)
          .fontColor(this.isFullDesktop() ? '#FF7A72' : 'rgba(255, 255, 255, 0.82)')
          .backgroundColor(Color.Transparent)
          .padding({ left: 8, right: 8 })
          .onClick(() => {
            SessionStore.getInstance().closeIndependentWindow(this.windowId);
          })
      }
      .height(32)
      .padding({ left: 6, right: 6 })
      .margin({ top: 8 })
      .backgroundColor('rgba(30, 30, 34, 0.58)')
      .backdropBlur(28)
      .borderRadius(16)
      .border({ width: 0.5, color: 'rgba(255, 255, 255, 0.20)' })
      .shadow({ radius: 20, color: 'rgba(0, 0, 0, 0.36)', offsetY: 4 })
      .zIndex(50)
    }
  }

  build() {
    Stack({ alignContent: Alignment.Top }) {
      RemoteSurfaceCanvas({
        windowId: this.windowId,
        remoteLogicalW: this.logicalW,
        remoteLogicalH: this.logicalH,
        touchWorkbenchMode: false,
        touchGestureMode: 'direct',
        showVirtualKeyboardBar: this.showSoftKeyboardBar,
        isPopover: false
      })
        .width('100%')
        .height('100%')

      if (this.decodedFrames === 0) {
        Column({ space: 8 }) {
          LoadingProgress().width(28).height(28).color('#60A5FA')
          Text(`正在连接「${this.displayTitle}」画面...`)
            .fontSize(12.5)
            .fontColor('#A1A1AA')
          if (this.diagLine.length > 0) {
            Text(this.diagLine)
              .fontSize(11)
              .fontFamily('monospace')
              .fontColor('#71717A')
          }
        }
        .justifyContent(FlexAlign.Center)
        .width('100%')
        .height('100%')
        .hitTestBehavior(HitTestMode.None)
      }

      // Floating remote child popovers (e.g. WeChat Emoji picker, right-click context menus, @mention popup)
      ForEach(this.childPopovers, (tw: WindowTopologyItem) => {
        Column() {
          RemoteSurfaceCanvas({
            windowId: tw.window_id,
            remoteLogicalW: Math.max(16, tw.width),
            remoteLogicalH: Math.max(16, tw.height),
            touchWorkbenchMode: false,
            touchGestureMode: 'direct',
            showVirtualKeyboardBar: false,
            isPopover: true
          })
            .width('100%')
            .height('100%')
        }
        .width(this.popoverRectW(tw))
        .height(this.popoverRectH(tw))
        .position({ x: this.popoverRectX(tw), y: this.popoverRectY(tw) })
        .borderRadius(10)
        .clip(true)
        .shadow({ radius: 22, color: 'rgba(0, 0, 0, 0.45)', offsetY: 6 })
        .zIndex(20)
      }, (tw: WindowTopologyItem) => `pop_${tw.window_id}_${Math.round(tw.width)}_${Math.round(tw.height)}`)

      this.FloatingCapsuleBar()

      // Non-intrusive drag-out received file save pill (for files dragged out of remote WeChat/apps)
      if (this.pendingDragOutPath.length > 0) {
        Row({ space: 10 }) {
          Column() {
            SymbolGlyph($r('sys.symbol.doc_plaintext_fill'))
              .fontSize(16)
              .fontColor(['#60A5FA'])
          }
          .width(32)
          .height(32)
          .borderRadius(9)
          .justifyContent(FlexAlign.Center)
          .backgroundColor('rgba(96, 165, 250, 0.16)')

          Column({ space: 1 }) {
            Text('已从远端拖出文件')
              .fontSize(10.5)
              .fontColor('#A1A1AA')
            Text(this.pendingDragOutName)
              .fontSize(12)
              .fontWeight(FontWeight.Medium)
              .fontColor('#FAFAFA')
              .maxLines(1)
              .textOverflow({ overflow: TextOverflow.Ellipsis })
              .constraintSize({ maxWidth: 180 })
          }
          .alignItems(HorizontalAlign.Start)

          Button('保存到桌面', { type: ButtonType.Capsule })
            .height(28)
            .fontSize(11.5)
            .fontWeight(FontWeight.Medium)
            .fontColor('#FFFFFF')
            .backgroundColor('#007AFF')
            .padding({ left: 12, right: 12 })
            .onClick(() => {
              const ctx = this.getUIContext().getHostContext() as common.UIAbilityContext;
              SessionStore.getInstance().savePendingDragOutFile(ctx);
            })

          Button({ type: ButtonType.Circle }) {
            SymbolGlyph($r('sys.symbol.xmark'))
              .fontSize(11)
              .fontWeight(FontWeight.Medium)
              .fontColor(['rgba(255, 255, 255, 0.70)'])
          }
          .width(24)
          .height(24)
          .backgroundColor('rgba(255, 255, 255, 0.10)')
          .onClick(() => {
            SessionStore.getInstance().dismissPendingDragOutFile();
          })
        }
        .padding({ left: 10, right: 10, top: 9, bottom: 9 })
        .backgroundColor('rgba(30, 30, 34, 0.66)')
        .backdropBlur(28)
        .borderRadius(16)
        .border({ width: 0.5, color: 'rgba(255, 255, 255, 0.20)' })
        .shadow({ radius: 20, color: 'rgba(0, 0, 0, 0.42)', offsetY: 5 })
        .position({ right: 14, bottom: 14 })
        .zIndex(60)
      }
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#09090B')
    .onAreaChange((_oldVal: Area, newVal: Area) => {
      const w = Number(newVal.width);
      const h = Number(newVal.height);
      if (w > 20 && h > 20) {
        this.pageW = w;
        this.pageH = h;
      }
    })
  }
}
