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
import { useRef } from 'react'
import { passEscape } from './hooks'

interface IconButtonProps extends Pick<ButtonProps, 'onClick' | 'className'> {
  label: string
  icon: LucideIcon
}

export function IconButton({ label, icon: Icon, ...props }: IconButtonProps) {
  const ref = useRef<HTMLButtonElement>(null)
  return (
    <TooltipProvider>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button ref={ref} variant="ghost" size="icon" aria-label={label} {...props}>
            <Icon aria-hidden className="size-4" />
          </Button>
        </TooltipTrigger>
        <TooltipContent
          // Focus alone shows the tooltip, so on the button Esc also does what it does without one.
          // Hovered with focus elsewhere (in a popover, say), it only hides the tooltip.
          onEscapeKeyDown={(e) => {
            if (e.target === ref.current) passEscape(e)
          }}
        >
          {label}
        </TooltipContent>
      </Tooltip>
    </TooltipProvider>
  )
}
