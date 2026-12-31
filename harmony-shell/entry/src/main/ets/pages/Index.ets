import { hilog } from '@kit.PerformanceAnalysisKit';
import wolfShell from 'libwolf_shell.so';

const LOG_DOMAIN: number = 0x00D0;
const LOG_TAG: string = 'WolfShell';
const DIAG_POLL_MS: number = 250;

interface DiagnosticsSnapshot {
  width?: number;
  height?: number;
  frame?: number;
  fps?: number;
  adapter?: string;
  backend?: string;
  foreground?: boolean;
  surfaceActive?: boolean;
  touchCount?: number;
  touchX?: number;
  touchY?: number;
  touchDown?: boolean;
  audioActive?: boolean;
  testTone?: boolean;
  error?: string;
}

@Entry
@Component
struct Index {
  @State surfaceLine: string = 'Surface: waiting';
  @State touchLine: string = 'Touch: 0 (0, 0)';
  @State errorLine: string = '';
  @State toneOn: boolean = false;
  private pollTimer: number = -1;

  aboutToAppear(): void {
    this.refreshDiagnostics();
    this.pollTimer = setInterval((): void => {
      this.refreshDiagnostics();
    }, DIAG_POLL_MS);
  }

  aboutToDisappear(): void {
    if (this.pollTimer !== -1) {
      clearInterval(this.pollTimer);
      this.pollTimer = -1;
    }
  }

  private refreshDiagnostics(): void {
    try {
      const raw: string = wolfShell.getDiagnosticsJson();
      const parsed: DiagnosticsSnapshot = JSON.parse(raw) as DiagnosticsSnapshot;
      const w: number = parsed.width ?? 0;
      const h: number = parsed.height ?? 0;
      const fps: number = parsed.fps ?? 0;
      const touchCount: number = parsed.touchCount ?? 0;
      const touchX: number = parsed.touchX ?? 0;
      const touchY: number = parsed.touchY ?? 0;
      const stateLabel: string = (parsed.surfaceActive ?? false) ? 'OK' : 'IDLE';
      this.surfaceLine = `${w}x${h}  ${fps.toFixed(1)} FPS  [${stateLabel}]`;
      this.touchLine = `Touch: ${touchCount} (${touchX.toFixed(0)}, ${touchY.toFixed(0)})`;
      this.errorLine = parsed.error ?? '';
      if (parsed.testTone !== undefined) {
        this.toneOn = parsed.testTone;
      }
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'getDiagnosticsJson parse failed: %{public}s', String(err));
    }
  }

  private toggleTestTone(): void {
    const next: boolean = !this.toneOn;
    try {
      wolfShell.setTestToneEnabled(next);
      this.toneOn = next;
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'setTestToneEnabled failed: %{public}s', String(err));
    }
  }

  build() {
    Stack({ alignContent: Alignment.TopStart }) {
      XComponent({
        id: 'wolf_xcomponent',
        type: XComponentType.SURFACE,
        libraryname: 'wolf_shell'
      })
        .width('100%')
        .height('100%')

      Column({ space: 4 }) {
        Text(this.surfaceLine)
          .fontSize(11)
          .fontColor('#FFFFFFFF')
        Text(this.touchLine)
          .fontSize(11)
          .fontColor('#FFD0D0D0')
        if (this.errorLine.length > 0) {
          Text(this.errorLine)
            .fontSize(10)
            .fontColor('#FFFF8A80')
            .maxLines(2)
        }
        Button(this.toneOn ? '440Hz Tone ON' : '440Hz Tone OFF')
          .fontSize(11)
          .height(26)
          .padding({ left: 10, right: 10 })
          .backgroundColor(this.toneOn ? '#CC2E7D32' : '#99333333')
          .fontColor('#FFFFFFFF')
          .onClick((): void => {
            this.toggleTestTone();
          })
      }
      .alignItems(HorizontalAlign.Start)
      .padding({ left: 8, right: 8, top: 6, bottom: 6 })
      .margin({ left: 12, top: 12 })
      .borderRadius(6)
      .backgroundColor('#80000000')
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#FF000000')
    .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT], [
      SafeAreaEdge.TOP,
      SafeAreaEdge.BOTTOM,
      SafeAreaEdge.START,
      SafeAreaEdge.END
    ])
  }
}
