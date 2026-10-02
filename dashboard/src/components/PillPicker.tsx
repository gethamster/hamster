import { Popover } from "@base-ui/react/popover";
import { Check, ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import "./pill-picker.css";

export function PillPicker({value,onChange,options,ariaLabel,disabled=false}: {
 value:string; onChange:(value:string)=>void; options:{value:string;label:string}[]; ariaLabel:string; disabled?:boolean;
}) {
 return <Popover.Root><Popover.Trigger render={<Button size="sm" variant="secondary" disabled={disabled} aria-label={ariaLabel}/>}>{options.find(option=>option.value===value)?.label || value}<ChevronDown size={14}/></Popover.Trigger>
 <Popover.Portal><Popover.Positioner sideOffset={6} align="end" className="pill-picker-positioner"><Popover.Popup className="pill-picker-popup" aria-label={ariaLabel}>
 {options.map(option=><Popover.Close key={option.value} render={<Button size="sm" variant="ghost" aria-pressed={value===option.value} onClick={()=>onChange(option.value)}/>}>{option.label}{value===option.value && <Check size={14}/>}</Popover.Close>)}
 </Popover.Popup></Popover.Positioner></Popover.Portal></Popover.Root>;
}
