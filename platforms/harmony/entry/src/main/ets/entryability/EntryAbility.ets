import { AbilityConstant, common, UIAbility, Want } from '@kit.AbilityKit';
import { display, window } from '@kit.ArkUI';
import { hilog } from '@kit.PerformanceAnalysisKit';
import wolfShell from 'libwolf_shell.so';

const LOG_DOMAIN: number = 0x00D0;
const LOG_TAG: string = 'WolfShell';
const ABILITY_CONTEXT_KEY: string = 'wolfAbilityContext';

export default class EntryAbility extends UIAbility {
  private mainWindow: window.Window | undefined = undefined;
  private windowStage: window.WindowStage | undefined = undefined;
  private avoidAreaListener: ((options: window.AvoidAreaOptions) => void) | undefined = undefined;
  private windowGeneration: number = 0;
  private windowDestroyed: boolean = false;

  onCreate(_want: Want, _launchParam: AbilityConstant.LaunchParam): void {
    hilog.info(LOG_DOMAIN, LOG_TAG, 'EntryAbility onCreate');
    AppStorage.setOrCreate<common.UIAbilityContext>(ABILITY_CONTEXT_KEY, this.context);
  }

  onDestroy(): void {
    hilog.info(LOG_DOMAIN, LOG_TAG, 'EntryAbility onDestroy');
    this.windowDestroyed = true;
    this.windowGeneration += 1;
    this.removeAvoidAreaListener();
    this.mainWindow = undefined;
    this.windowStage = undefined;
    AppStorage.delete(ABILITY_CONTEXT_KEY);
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    hilog.info(LOG_DOMAIN, LOG_TAG, 'EntryAbility onWindowStageCreate');
    AppStorage.setOrCreate<common.UIAbilityContext>(ABILITY_CONTEXT_KEY, this.context);
    this.removeAvoidAreaListener();
    this.windowGeneration += 1;
    const generation: number = this.windowGeneration;
    this.windowDestroyed = false;
    this.windowStage = windowStage;
    this.mainWindow = undefined;
    try {
      wolfShell.startStagingAndGame(
        this.context.resourceManager,
        this.context.filesDir,
        this.context.cacheDir
      );
    } catch (err) {
      hilog.error(LOG_DOMAIN, LOG_TAG, 'startStagingAndGame failed: %{public}s', String(err));
    }
    this.configureWindowAndLoad(windowStage, generation).catch((): void => {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'configureWindowAndLoad rejected unexpectedly');
    });
  }

  private isWindowGenerationActive(windowStage: window.WindowStage, generation: number): boolean {
    return !this.windowDestroyed
      && generation === this.windowGeneration
      && this.windowStage === windowStage;
  }

  private removeAvoidAreaListener(): void {
    const win: window.Window | undefined = this.mainWindow;
    const listener: ((options: window.AvoidAreaOptions) => void) | undefined = this.avoidAreaListener;
    this.avoidAreaListener = undefined;
    if (win === undefined || listener === undefined) {
      return;
    }
    try {
      win.off('avoidAreaChange', listener);
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'avoidAreaChange unsubscribe failed: %{public}s', String(err));
    }
  }

  private async configureWindowAndLoad(
    windowStage: window.WindowStage,
    generation: number = this.windowGeneration
  ): Promise<void> {
    try {
      const win: window.Window = await windowStage.getMainWindow();
      if (!this.isWindowGenerationActive(windowStage, generation)) {
        return;
      }
      this.mainWindow = win;

      try {
        await win.setWindowLayoutFullScreen(true);
      } catch (err) {
        hilog.warn(LOG_DOMAIN, LOG_TAG, 'setWindowLayoutFullScreen failed: %{public}s', String(err));
      }
      if (!this.isWindowGenerationActive(windowStage, generation)) {
        return;
      }

      try {
        await win.setWindowSystemBarEnable([]);
      } catch (err) {
        hilog.warn(LOG_DOMAIN, LOG_TAG, 'setWindowSystemBarEnable failed: %{public}s', String(err));
      }
      if (!this.isWindowGenerationActive(windowStage, generation)) {
        return;
      }

      this.pushSafeAreaInsets(win);

      const listener: (options: window.AvoidAreaOptions) => void = (options: window.AvoidAreaOptions): void => {
        if (!this.isWindowGenerationActive(windowStage, generation)) {
          return;
        }
        if (
          options.type === window.AvoidAreaType.TYPE_SYSTEM ||
          options.type === window.AvoidAreaType.TYPE_CUTOUT ||
          options.type === window.AvoidAreaType.TYPE_NAVIGATION_INDICATOR
        ) {
          this.pushSafeAreaInsets(win);
        }
      };
      try {
        win.on('avoidAreaChange', listener);
        if (!this.isWindowGenerationActive(windowStage, generation) || this.mainWindow !== win) {
          try {
            win.off('avoidAreaChange', listener);
          } catch (offErr) {
            hilog.warn(LOG_DOMAIN, LOG_TAG, 'avoidAreaChange rollback failed: %{public}s', String(offErr));
          }
          return;
        }
        this.avoidAreaListener = listener;
      } catch (err) {
        hilog.warn(LOG_DOMAIN, LOG_TAG, 'avoidAreaChange subscribe failed: %{public}s', String(err));
      }
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'getMainWindow failed: %{public}s', String(err));
      return;
    }

    if (!this.isWindowGenerationActive(windowStage, generation)) {
      return;
    }
    try {
      await windowStage.loadContent('pages/Index');
      if (!this.isWindowGenerationActive(windowStage, generation)) {
        return;
      }
      hilog.info(LOG_DOMAIN, LOG_TAG, 'Loaded pages/Index');
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'loadContent pages/Index failed: %{public}s', String(err));
    }
  }

  private pushSafeAreaInsets(win: window.Window): void {
    let left: number = 0;
    let top: number = 0;
    let right: number = 0;
    let bottom: number = 0;
    const types: window.AvoidAreaType[] = [
      window.AvoidAreaType.TYPE_SYSTEM,
      window.AvoidAreaType.TYPE_CUTOUT,
      window.AvoidAreaType.TYPE_NAVIGATION_INDICATOR
    ];

    for (let i: number = 0; i < types.length; i++) {
      try {
        const area: window.AvoidArea = win.getWindowAvoidArea(types[i]);
        left = Math.max(left, area.leftRect.width);
        top = Math.max(top, area.topRect.height);
        right = Math.max(right, area.rightRect.width);
        bottom = Math.max(bottom, area.bottomRect.height);
      } catch (err) {
        hilog.warn(LOG_DOMAIN, LOG_TAG, 'getWindowAvoidArea(%{public}d) failed: %{public}s', types[i], String(err));
      }
    }

    let densityPixels: number = 1.0;
    try {
      const defaultDisplay: display.Display = display.getDefaultDisplaySync();
      if (defaultDisplay.densityPixels > 0) {
        densityPixels = defaultDisplay.densityPixels;
      }
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'getDefaultDisplaySync failed: %{public}s', String(err));
    }

    try {
      wolfShell.setSafeAreaInsets(left, top, right, bottom, densityPixels);
      hilog.info(
        LOG_DOMAIN,
        LOG_TAG,
        'SafeArea insets L=%{public}d T=%{public}d R=%{public}d B=%{public}d dpi=%{public}f',
        left,
        top,
        right,
        bottom,
        densityPixels
      );
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'setSafeAreaInsets failed: %{public}s', String(err));
    }
  }

  onWindowStageDestroy(): void {
    hilog.info(LOG_DOMAIN, LOG_TAG, 'EntryAbility onWindowStageDestroy');
    if (this.windowDestroyed) {
      return;
    }
    this.windowDestroyed = true;
    this.windowGeneration += 1;
    this.removeAvoidAreaListener();
    this.mainWindow = undefined;
    this.windowStage = undefined;
  }

  onMemoryLevel(level: AbilityConstant.MemoryLevel): void {
    let levelName: string = 'OTHER';
    switch (level) {
      case AbilityConstant.MemoryLevel.MEMORY_LEVEL_MODERATE:
        levelName = 'MEMORY_LEVEL_MODERATE';
        break;
      case AbilityConstant.MemoryLevel.MEMORY_LEVEL_LOW:
        levelName = 'MEMORY_LEVEL_LOW';
        break;
      case AbilityConstant.MemoryLevel.MEMORY_LEVEL_CRITICAL:
        levelName = 'MEMORY_LEVEL_CRITICAL';
        break;
      default:
        levelName = 'OTHER';
        break;
    }
    hilog.warn(
      LOG_DOMAIN,
      LOG_TAG,
      'Memory level warning: level=%{public}d name=%{public}s',
      level,
      levelName
    );
    try {
      wolfShell.notifyMemoryLevel(level);
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'notifyMemoryLevel(%{public}d) failed: %{public}s', level, String(err));
    }
  }

  onForeground(): void {
    hilog.info(LOG_DOMAIN, LOG_TAG, 'EntryAbility onForeground');
    // Ability-scoped native state only; never dereference mainWindow after stage destroy.
    try {
      wolfShell.setLifecycleState(true);
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'setLifecycleState(true) failed: %{public}s', String(err));
    }
  }

  onBackground(): void {
    hilog.info(LOG_DOMAIN, LOG_TAG, 'EntryAbility onBackground');
    try {
      wolfShell.setLifecycleState(false);
    } catch (err) {
      hilog.warn(LOG_DOMAIN, LOG_TAG, 'setLifecycleState(false) failed: %{public}s', String(err));
    }
  }
}
