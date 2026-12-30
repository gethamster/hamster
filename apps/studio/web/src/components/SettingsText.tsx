import { settingsParts } from "../markdown.mjs";

/** One plain line, as written, with each Settings page it names (`Settings → Instance → Inference →
 * Models`) as a link to that page. Studio's own sentences name the page a person repairs something
 * on, such as a thread without a model. */
export function SettingsText({ text }: { text: string }) {
  return settingsParts(text).map((part, index) => part.href
    ? <a key={index} href={part.href} className="underline underline-offset-4 hover:text-foreground">{part.text}</a>
    : part.text);
}
