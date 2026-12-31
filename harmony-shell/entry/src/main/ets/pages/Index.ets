import { common } from '@kit.AbilityKit';
import { fileIo, picker, WriteOptions } from '@kit.CoreFileKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import wolfShell from 'libwolf_shell.so';

const LOG_DOMAIN: number = 0x00D0;
const LOG_TAG: string = 'WolfShell';
const ABILITY_CONTEXT_KEY: string = 'wolfAbilityContext';
const STATUS_POLL_MS: number = 200;
const PICKER_POLL_MS: number = 350;
const COPY_CHUNK_BYTES: number = 65536;
const MAX_SAFE_NAME_LEN: number = 80;

// Matches crates/wolf-shell/src/mobile_host.rs
const PICKER_STATUS_OK: number = 0;
const PICKER_STATUS_CANCELLED: number = 1;
const PICKER_STATUS_ERROR: number = 2;

type HostStage = 'idle' | 'staging' | 'ready' | 'error';

interface HostStatus {
  stage?: string;
  stagedFiles?: number;
  totalFiles?: number;
  error?: string;
}

interface PickerRequest {
  requestId?: number;
  kind?: string;
  suggestedName?: string;
  stagedPath?: string;
}

function sanitizeBaseName(rawName: string, fallbackName: string): string {
  let decoded: string = rawName;
  try {
    decoded = decodeURIComponent(rawName);
  } catch (_err) {
    decoded = rawName;
  }

  const slashIdx: number = Math.max(decoded.lastIndexOf('/'), decoded.lastIndexOf('\\'));
  const leaf: string = slashIdx >= 0 ? decoded.substring(slashIdx + 1) : decoded;
  if (leaf.length === 0 || leaf === '.' || leaf === '..') {
    return fallbackName;
  }

  const lowerLeaf: string = leaf.toLowerCase();
  let ext: string = '';
  let stemRaw: string = leaf;
  if (lowerLeaf.endsWith('.sav')) {
    ext = '.sav';
    stemRaw = leaf.substring(0, leaf.length - 4);
  } else if (lowerLeaf.endsWith('.zip')) {
    ext = '.zip';
    stemRaw = leaf.substring(0, leaf.length - 4);
  }

  const noDots: string = stemRaw.replace(/\.\./g, '_');
  const cleaned: string = noDots
    .replace(/[^A-Za-z0-9._-]/g, '_')
    .replace(/_+/g, '_')
    .replace(/^[._-]+|[._-]+$/g, '');

  const maxStemLen: number = Math.max(1, MAX_SAFE_NAME_LEN - ext.length);
  const finalStem: string = cleaned.length > 0 ? cleaned.substring(0, maxStemLen) : 'import';
  const result: string = `${finalStem}${ext}`;
  if (result.length === 0 || result.includes('/') || result.includes('\\') || result.includes('..')) {
    return fallbackName;
  }
  return result;
}

function copyFileDescriptors(srcFd: number, dstFd: number): void {
  const buffer: ArrayBuffer = new ArrayBuffer(COPY_CHUNK_BYTES);
  let bytesRead: number = fileIo.readSync(srcFd, buffer);
  while (bytesRead > 0) {
    let writtenTotal: number = 0;
    while (writtenTotal < bytesRead) {
      const chunk: ArrayBuffer = writtenTotal === 0 ? buffer : buffer.slice(writtenTotal, bytesRead);
      const writeOpts: WriteOptions = { length: bytesRead - writtenTotal };
      const written: number = fileIo.writeSync(dstFd, chunk, writeOpts);
      if (written <= 0) {
        throw new Error('Write returned 0 bytes');
      }
      writtenTotal += written;
    }
    bytesRead = fileIo.readSync(srcFd, buffer);
  }
}

function unlinkBestEffort(path: string): void {
  if (path.length === 0) {
    return;
  }
  try {
    fileIo.unlinkSync(path);
  } catch (_err) {
    // Best-effort cleanup of temp/staged files.
  }
}

function closeBestEffort(file: fileIo.File | undefined): void {
  if (file === undefined) {
    return;
  }
  try {
    fileIo.closeSync(file);
  } catch (_err) {
    // Best-effort fd cleanup.
  }
}

@Entry
@Component
struct Index {
  @State stage: HostStage = 'idle';
  @State stagedFiles: number = 0;
  @State totalFiles: number = 0;
  @State errorMessage: string = '';

  private pollTimer: number = -1;
  private pollIntervalMs: number = 0;
  private pickerBusy: boolean = false;

  aboutToAppear(): void {
    this.pollStatus();
    this.schedulePoll(this.stage === 'ready' ? PICKER_POLL_MS : STATUS_POLL_MS);
  }

  aboutToDisappear(): void {
    this.clearPollTimer();
  }

  private clearPollTimer(): void {
    if (this.pollTimer !== -1) {
      clearInterval(this.pollTimer);
      this.pollTimer = -1;
      this.pollIntervalMs = 0;
    }
  }

  private schedulePoll(intervalMs: number): void {
    if (this.pollTimer !== -1 && this.pollIntervalMs === intervalMs) {
      return;
    }
    this.clearPollTimer();
    this.pollIntervalMs = intervalMs;
    this.pollTimer = setInterval((): void => {
      if (this.stage !== 'ready') {
        const currentStage: HostStage = this.pollStatus();
        if (currentStage === 'ready') {
          this.schedulePoll(PICKER_POLL_MS);
        }
      } else {
        this.pollPicker();
      }
    }, intervalMs);
  }

  private pollStatus(): HostStage {
    try {
      const raw: string = wolfShell.getStatusJson();
      if (raw.length === 0) {
        return this.stage;
      }
      const parsed: HostStatus = JSON.parse(raw) as HostStatus;
      const nextStage: string = parsed.stage ?? 'idle';
      if (nextStage === 'ready') {
        this.stage = 'ready';
        this.errorMessage = '';
      } else if (nextStage === 'error') {
        this.stage = 'error';
        this.errorMessage = parsed.error ?? '资源准备失败';
      } else if (nextStage === 'staging') {
        this.stage = 'staging';
        this.stagedFiles = parsed.stagedFiles ?? 0;
        this.totalFiles = parsed.totalFiles ?? 0;
      } else {
        this.stage = 'idle';
      }
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'getStatusJson parse failed: %{public}s', String(err));
    }
    return this.stage;
  }

  private pollPicker(): void {
    if (this.pickerBusy) {
      return;
    }
    let raw: string = '';
    try {
      raw = wolfShell.pollPickerRequest();
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'pollPickerRequest failed: %{public}s', String(err));
      return;
    }
    if (raw.length === 0) {
      return;
    }

    let requestId: number = -1;
    let kind: string = '';
    let suggestedNameRaw: string = '';
    let stagedPathRaw: string = '';
    try {
      const req: PickerRequest = JSON.parse(raw) as PickerRequest;
      requestId = req.requestId ?? -1;
      kind = req.kind ?? '';
      suggestedNameRaw = req.suggestedName ?? '';
      stagedPathRaw = req.stagedPath ?? '';
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'pollPickerRequest JSON parse failed: %{public}s', String(err));
      return;
    }

    if (requestId <= 0 || kind.length === 0) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'Ignoring malformed picker request: %{public}s', raw);
      return;
    }

    const abilityContext: common.UIAbilityContext | undefined =
      AppStorage.get<common.UIAbilityContext>(ABILITY_CONTEXT_KEY);
    if (abilityContext === undefined) {
      hilog.error(LOG_DOMAIN, LOG_TAG, 'Missing UIAbilityContext for picker request %{public}d', requestId);
      if (kind === 'export') {
        unlinkBestEffort(stagedPathRaw);
      }
      this.deliverResultSafe(requestId, 'Missing UIAbilityContext', PICKER_STATUS_ERROR);
      return;
    }

    this.pickerBusy = true;
    if (kind === 'import') {
      this.handleImportPicker(abilityContext, requestId);
    } else if (kind === 'export') {
      const suggestedName: string = sanitizeBaseName(suggestedNameRaw, 'ImoutoLife-saves.zip');
      this.handleExportPicker(abilityContext, requestId, suggestedName, stagedPathRaw);
    } else {
      this.pickerBusy = false;
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'Unknown picker request kind: %{public}s', kind);
      this.deliverResultSafe(requestId, `Unknown picker kind: ${kind}`, PICKER_STATUS_ERROR);
    }
  }

  private deliverResultSafe(requestId: number, path: string, status: number): void {
    try {
      wolfShell.deliverPickerResult(requestId, path, status);
    } catch (err) {
      hilog.error(LOG_DOMAIN, LOG_TAG, 'deliverPickerResult failed: %{public}s', String(err));
    }
  }

  private async handleImportPicker(
    abilityContext: common.UIAbilityContext,
    requestId: number
  ): Promise<void> {
    let tmpPath: string = '';
    let srcFile: fileIo.File | undefined = undefined;
    let dstFile: fileIo.File | undefined = undefined;
    let committed: boolean = false;
    try {
      const documentPicker: picker.DocumentViewPicker = new picker.DocumentViewPicker(abilityContext);
      const selectOpts: picker.DocumentSelectOptions = {
        maxSelectNumber: 1,
        fileSuffixFilters: ['.sav', '.zip']
      };
      const uris: Array<string> = await documentPicker.select(selectOpts);
      if (!uris || uris.length === 0) {
        this.deliverResultSafe(requestId, '', PICKER_STATUS_CANCELLED);
        return;
      }

      const uri: string = uris[0];
      srcFile = fileIo.openSync(uri, fileIo.OpenMode.READ_ONLY);

      let rawName: string = uri;
      try {
        if (srcFile.name.length > 0) {
          rawName = srcFile.name;
        }
      } catch (_err) {
        rawName = uri;
      }

      const safeName: string = sanitizeBaseName(rawName, 'import.sav');
      const importDir: string = `${abilityContext.cacheDir}/import_tmp`;
      if (!fileIo.accessSync(importDir)) {
        fileIo.mkdirSync(importDir, true);
      }

      tmpPath = `${importDir}/${requestId}_${safeName}`;
      dstFile = fileIo.openSync(
        tmpPath,
        fileIo.OpenMode.WRITE_ONLY | fileIo.OpenMode.CREATE | fileIo.OpenMode.TRUNC
      );
      copyFileDescriptors(srcFile.fd, dstFile.fd);
      closeBestEffort(dstFile);
      dstFile = undefined;
      closeBestEffort(srcFile);
      srcFile = undefined;

      committed = true;
      this.deliverResultSafe(requestId, tmpPath, PICKER_STATUS_OK);
    } catch (err) {
      closeBestEffort(dstFile);
      dstFile = undefined;
      closeBestEffort(srcFile);
      srcFile = undefined;
      unlinkBestEffort(tmpPath);
      hilog.error(LOG_DOMAIN, LOG_TAG, 'Import picker failed: %{public}s', String(err));
      this.deliverResultSafe(requestId, String(err), PICKER_STATUS_ERROR);
    } finally {
      closeBestEffort(dstFile);
      closeBestEffort(srcFile);
      if (!committed) {
        unlinkBestEffort(tmpPath);
      }
      this.pickerBusy = false;
    }
  }

  private async handleExportPicker(
    abilityContext: common.UIAbilityContext,
    requestId: number,
    suggestedName: string,
    stagedPath: string
  ): Promise<void> {
    let srcFile: fileIo.File | undefined = undefined;
    let dstFile: fileIo.File | undefined = undefined;
    try {
      if (stagedPath.length === 0) {
        throw new Error('Missing stagedPath for export');
      }

      const documentPicker: picker.DocumentViewPicker = new picker.DocumentViewPicker(abilityContext);
      const saveOpts: picker.DocumentSaveOptions = {
        newFileNames: [suggestedName]
      };
      const uris: Array<string> = await documentPicker.save(saveOpts);
      if (!uris || uris.length === 0) {
        unlinkBestEffort(stagedPath);
        this.deliverResultSafe(requestId, '', PICKER_STATUS_CANCELLED);
        return;
      }

      srcFile = fileIo.openSync(stagedPath, fileIo.OpenMode.READ_ONLY);
      dstFile = fileIo.openSync(
        uris[0],
        fileIo.OpenMode.WRITE_ONLY | fileIo.OpenMode.CREATE | fileIo.OpenMode.TRUNC
      );
      copyFileDescriptors(srcFile.fd, dstFile.fd);
      closeBestEffort(dstFile);
      dstFile = undefined;
      closeBestEffort(srcFile);
      srcFile = undefined;
      unlinkBestEffort(stagedPath);

      this.deliverResultSafe(requestId, '', PICKER_STATUS_OK);
    } catch (err) {
      closeBestEffort(dstFile);
      dstFile = undefined;
      closeBestEffort(srcFile);
      srcFile = undefined;
      unlinkBestEffort(stagedPath);
      hilog.error(LOG_DOMAIN, LOG_TAG, 'Export picker failed: %{public}s', String(err));
      this.deliverResultSafe(requestId, String(err), PICKER_STATUS_ERROR);
    } finally {
      closeBestEffort(dstFile);
      closeBestEffort(srcFile);
      unlinkBestEffort(stagedPath);
      this.pickerBusy = false;
    }
  }

  private getProgressValue(): number {
    if (this.totalFiles <= 0) {
      return 0;
    }
    return Math.min(Math.max(0, this.stagedFiles), this.totalFiles);
  }

  private getProgressTotal(): number {
    return this.totalFiles > 0 ? this.totalFiles : 100;
  }

  build() {
    Stack({ alignContent: Alignment.Center }) {
      XComponent({
        id: 'wolf_xcomponent',
        type: XComponentType.SURFACE,
        libraryname: 'wolf_shell'
      })
        .width('100%')
        .height('100%')

      if (this.stage === 'idle' || this.stage === 'staging') {
        Column({ space: 12 }) {
          Progress({
            value: this.getProgressValue(),
            total: this.getProgressTotal(),
            type: ProgressType.Linear
          })
            .width(240)
            .color('#FFFFFFFF')
            .backgroundColor('#33FFFFFF')
            .style({ strokeWidth: 3 })

          Text('正在准备游戏资源…')
            .fontSize(14)
            .fontColor('#FFE0E0E0')

          if (this.totalFiles > 0) {
            Text(`${this.stagedFiles} / ${this.totalFiles}`)
              .fontSize(12)
              .fontColor('#FF9E9EA8')
          }
        }
        .justifyContent(FlexAlign.Center)
        .alignItems(HorizontalAlign.Center)
        .width('100%')
        .height('100%')
        .backgroundColor('#E60B0B0F')
      } else if (this.stage === 'error') {
        Column() {
          Column({ space: 10 }) {
            Text('启动失败')
              .fontSize(16)
              .fontWeight(FontWeight.Medium)
              .fontColor('#FFFF8A80')
            Text(this.errorMessage.length > 0 ? this.errorMessage : '资源准备失败')
              .fontSize(13)
              .fontColor('#FFE0E0E0')
              .textAlign(TextAlign.Center)
          }
          .alignItems(HorizontalAlign.Center)
          .padding(24)
          .constraintSize({ maxWidth: 420 })
          .borderRadius(12)
          .backgroundColor('#FF1A1A20')
        }
        .justifyContent(FlexAlign.Center)
        .alignItems(HorizontalAlign.Center)
        .width('100%')
        .height('100%')
        .backgroundColor('#E60B0B0F')
      }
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
