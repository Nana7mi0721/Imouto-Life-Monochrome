export const setLifecycleState: (active: boolean) => void;
export const setSafeAreaInsets: (
  left: number,
  top: number,
  right: number,
  bottom: number,
  dpi: number
) => void;
export const startStagingAndGame: (
  resMgr: object,
  filesDir: string,
  cacheDir: string
) => void;
export const pollPickerRequest: () => string;
// status matches mobile_host.rs: 0 = OK, 1 = CANCELLED, 2 = ERROR
export const deliverPickerResult: (
  requestId: number,
  path: string,
  status: number
) => void;
export const notifyMemoryLevel: (level: number) => void;
export const notifyBackPressed: () => boolean;
export const getStatusJson: () => string;
export const getDiagnosticsJson: () => string;
