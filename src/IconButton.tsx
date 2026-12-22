// An icon-only ghost button: its label is its accessible name and the tooltip that shows sighted
// users the same. It brings its own TooltipProvider, so a view can use one anywhere.
import {
  Button,
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
  type ButtonProps,
} from '@crawfordyoung/ui'
import type { LucideIcon } from 'lucide-react'

interface IconButtonProps extends Pick<ButtonProps, 'onClick' | 'className'> {
  label: string
  icon: LucideIcon
}

export function IconButton({ label, icon: Icon, ...props }: IconButtonProps) {
  return (
    <TooltipProvider>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button variant="ghost" size="icon" aria-label={label} {...props}>
            <Icon aria-hidden className="size-4" />
          </Button>
        </TooltipTrigger>
        <TooltipContent>{label}</TooltipContent>
      </Tooltip>
    </TooltipProvider>
  )
}
