import { createContext, useContext, type ReactNode } from "react";

const SettingsLayoutContext = createContext(false);
export const useSettingsLayout = () => useContext(SettingsLayoutContext);

/** Settings share one vertical rhythm; headers and sections do not add their own margins. */
export function SettingsLayout({ children }: { children: ReactNode }) {
  return <SettingsLayoutContext.Provider value={true}>
    <div data-slot="settings-page" className="grid min-w-0 gap-5">{children}</div>
  </SettingsLayoutContext.Provider>;
}
