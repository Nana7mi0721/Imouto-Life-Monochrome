export const setLifecycleState: (active: boolean) => void;
export const setSafeAreaInsets: (
  left: number,
  top: number,
  right: number,
  bottom: number,
  dpi: number
) => void;
export const setTestToneEnabled: (enabled: boolean) => void;
export const getDiagnosticsJson: () => string;
