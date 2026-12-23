// What is wrong with strate itself, over every view (#272): the host keeps the list, says when it
// changes with `store-changed`, and drops a notice when its cause ends. So nothing here is dismissed.
import { Alert, AlertDescription } from '@crawfordyoung/ui'
import { TriangleAlert } from 'lucide-react'
import { notices } from './api'
import { useLoad, useStoreVersion } from './hooks'

export function Notices() {
  const loaded = useLoad('notices', useStoreVersion(), notices)
  const list = loaded && 'value' in loaded ? loaded.value : []
  return (
    // There while empty: a screen reader only announces what lands in a status it already knows.
    <div role="status" className="relative max-h-1/2 flex-none overflow-y-auto">
      {list.length > 0 && (
        <ul>
          {list.map(({ id, title, place, detail }) => (
            <li key={id} className="select-text wrap-anywhere">
              {/* The list is the one live region, so the library's own `alert` role goes. */}
              <Alert
                role={undefined}
                variant="warning"
                className="flex gap-2 rounded-none px-4 py-2"
              >
                <TriangleAlert aria-hidden="true" className="mt-0.5 size-4 flex-none" />
                <div className="min-w-0 flex-1">
                  <AlertDescription className="font-semibold">{title}</AlertDescription>
                  {place && <AlertDescription>{place}</AlertDescription>}
                  {/* Beside the descriptions, not in one: those are <p>. A failed migration
                      carries its whole SQL, so it is capped and scrolls. */}
                  <div
                    role="group"
                    aria-label={title}
                    tabIndex={0}
                    className="-mx-1 max-h-24 overflow-y-auto rounded px-1 text-sm whitespace-pre-wrap text-muted-foreground outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                  >
                    {detail}
                  </div>
                </div>
              </Alert>
            </li>
          ))}
        </ul>
      )}
    </div>
  )
}
