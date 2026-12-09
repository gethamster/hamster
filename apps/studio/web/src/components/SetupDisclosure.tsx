import type { ComponentProps } from 'react';
import { ChevronDown } from 'lucide-react';
import { cn } from 'cn';
import { Button } from './ui/button';

/** A setup disclosure stays a spacious row, including while expanded. */
export function SetupDisclosure({ children, className, ...props }: ComponentProps<typeof Button>) {
  return <Button {...props} variant="ghost" className={cn('h-auto min-h-11 w-full justify-start gap-3 rounded-lg px-3 py-2 text-left text-sm whitespace-normal aria-expanded:bg-transparent', className)}>
    {children}<ChevronDown className="ml-auto size-4 group-aria-expanded/button:rotate-180" aria-hidden="true" />
  </Button>;
}
