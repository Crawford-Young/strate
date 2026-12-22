// The views' waiting and empty states, each the library's piece set up one way: a loading line is
// one polite status with a silent spinner, and an empty state always carries an icon.
import { BorderTrace, EmptyState } from '@crawfordyoung/ui'
import type { LucideIcon } from 'lucide-react'

export function LoadingState({ message }: { message: string }) {
  return (
    <div
      role="status"
      className="flex h-full items-center justify-center gap-2 py-16 text-sm text-muted-foreground"
    >
      {/* Hidden: the spinner is a status of its own, and the line already says it. */}
      <span aria-hidden="true" className="flex">
        <BorderTrace size="sm" />
      </span>
      {message}
    </div>
  )
}

export function IconEmptyState({ icon: Icon, message }: { icon: LucideIcon; message: string }) {
  // Important, since EmptyState sizes a direct svg child itself, with a stronger selector.
  return <EmptyState icon={<Icon className="size-6!" />} message={message} />
}
