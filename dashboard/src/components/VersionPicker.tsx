import { PillPicker } from "./PillPicker";

export function VersionPicker({versions,value,onChange}: {
 versions:{value:string;label:string}[];value:string;onChange:(value:string)=>void;
}) {
 return <PillPicker value={value} onChange={onChange} options={versions} ariaLabel="Choose version"/>;
}
