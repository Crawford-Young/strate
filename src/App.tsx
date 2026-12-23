// The app root: the live view, the full-screen Audit view (#27) and the search over both (#20). LiveShell stays mounted while
// Audit shows, so panel prefs and the picked tab survive a visit. Hiding it is safe for the saved
// sizes: react-resizable-panels skips a resize to a 0-px group instead of reporting a layout.
import { useRef, useState } from 'react'
import { flushSync } from 'react-dom'
import { AuditView } from './AuditView'
import { LiveShell, type LiveShellHandle } from './LiveShell'
import { Notices } from './Notices'
import { SearchPalette } from './SearchPalette'

type View = 'live' | 'audit'

export function App() {
  const [view, setView] = useState<View>('live')
  const auditButtonRef = useRef<HTMLButtonElement>(null)
  const shellRef = useRef<LiveShellHandle>(null)
  const shell = () => shellRef.current as LiveShellHandle
  const backToLive = () => {
    // Render the live view first: a hidden button can't take focus.
    flushSync(() => setView('live'))
    ;(auditButtonRef.current as HTMLButtonElement).focus()
  }
  return (
    <div className="flex h-screen flex-col bg-background">
      <Notices />
      <LiveShell
        ref={shellRef}
        hidden={view !== 'live'}
        auditButtonRef={auditButtonRef}
        onOpenAudit={() => setView('audit')}
      />
      <AuditView hidden={view !== 'audit'} onBack={backToLive} />
      <SearchPalette
        onPick={(result) => {
          // The console is the live view's, and its panel can't open while hidden.
          flushSync(() => setView('live'))
          shell().openHistory(result)
        }}
        onPicked={() => shell().focusConsole()}
      />
    </div>
  )
}
