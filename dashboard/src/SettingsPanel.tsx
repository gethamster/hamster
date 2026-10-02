import { useEffect, useState } from "react";
import { Dialog } from "@base-ui/react/dialog";
import { Monitor, Moon, Sun, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PageTabs } from "./components/PageTabs";
import { APPEARANCE_EVENT, readAppearance, setAppearance } from "./appearance.mjs";
import "./settings-panel.css";

export function SettingsPanel({open,onOpenChange}:{open:boolean;onOpenChange:(open:boolean)=>void}) {
  const [mode,setMode]=useState(() => {try{return readAppearance(window.localStorage);}catch{return "system";}});
  const [error,setError]=useState("");
  useEffect(() => {
    const change=(event:Event)=>setMode((event as CustomEvent).detail);
    window.addEventListener(APPEARANCE_EVENT,change);
    return ()=>window.removeEventListener(APPEARANCE_EVENT,change);
  },[]);
  return <Dialog.Root open={open} onOpenChange={onOpenChange}>
    <Dialog.Portal><Dialog.Backdrop className="settings-backdrop" />
      <Dialog.Popup className="settings-panel" aria-describedby={undefined}>
        <aside className="settings-navigation">
          <Dialog.Title>Settings</Dialog.Title>
          <Button variant="secondary" aria-current="page"><Sun size={16}/>Appearance</Button>
        </aside>
        <div className="settings-content">
          <Dialog.Close render={<Button variant="ghost" size="icon-sm" className="settings-close" aria-label="Close settings"/>}><X size={18}/></Dialog.Close>
          <PageContent spacing="responsive">
            <PanelContentHeader title="Appearance" />
            <div className="settings-appearance-row compact-controls">
              <span>Mode</span>
              <PageTabs ariaLabel="Appearance mode" value={mode} onChange={value=>{
                try {const saved=setAppearance(value,window,document);setError(saved ? "" : "Appearance changed, but could not be saved.");} catch {setError("Appearance changed, but could not be saved.");}
              }} items={[{value:"system",label:<><Monitor size={16}/>System</>},{value:"light",label:<><Sun size={16}/>Light</>},{value:"dark",label:<><Moon size={16}/>Dark</>}]} />
            </div>
            {error && <p role="alert">{error}</p>}
          </PageContent>
        </div>
      </Dialog.Popup>
    </Dialog.Portal>
  </Dialog.Root>;
}
