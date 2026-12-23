import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { searchResult } from '../tests/search-fixtures'
import { search, type SearchResult } from './api'
import { SearchPalette } from './SearchPalette'

vi.mock('./api', () => ({ search: vi.fn() }))

const searchMock = vi.mocked(search)
const onPick = vi.fn()
const onPicked = vi.fn()

const lead = searchResult({
  id: 12,
  kind: 'orchestrator',
  agentId: null,
  name: 'lorem-lead',
  description: null,
  cwd: '/work/lorem',
  links: [7, 9, 12],
  lastMs: new Date(2026, 9, 14, 9).getTime(),
})
const builder = searchResult({ id: 20, name: 'lorem-builder' })

beforeEach(() => {
  searchMock.mockReset().mockResolvedValue([lead, builder])
  onPick.mockReset()
  onPicked.mockReset()
  render(
    <>
      <button type="button">Before</button>
      <SearchPalette onPick={onPick} onPicked={onPicked} />
    </>,
  )
  screen.getByRole('button', { name: 'Before' }).focus()
})

const ctrlK = (init: KeyboardEventInit = {}) =>
  fireEvent.keyDown(document.activeElement as Element, { key: 'k', ctrlKey: true, ...init })
const input = () => screen.getByRole('combobox', { name: 'Search agents' })
const type = (value: string) => fireEvent.change(input(), { target: { value } })
const options = () => screen.getAllByRole('option')
const chosen = () => screen.getByRole('option', { selected: true })
const open = () => {
  ctrlK()
  return screen.findByRole('dialog', { name: 'Search agents' })
}

describe('opening and closing', () => {
  it('opens on Ctrl K, Caps Lock on or not, and on Cmd K, with the input focused', async () => {
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    // The browser's own Ctrl K is held off.
    expect(ctrlK({ key: 'K' })).toBe(false)
    await screen.findByRole('dialog', { name: 'Search agents' })
    expect(input()).toHaveFocus()
    fireEvent.keyDown(input(), { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    ctrlK({ ctrlKey: false, metaKey: true })
    expect(await screen.findByRole('dialog')).toBeInTheDocument()
  })

  it('leaves K alone, and Ctrl K with Shift or Alt, and other Ctrl keys', () => {
    for (const init of [{ ctrlKey: false }, { shiftKey: true }, { altKey: true }, { key: 'j' }])
      expect(ctrlK(init)).toBe(true)
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it('returns focus to where it was on Esc, a second Ctrl K leaving that alone', async () => {
    await open()
    expect(ctrlK()).toBe(false)
    fireEvent.keyDown(input(), { key: 'Escape' })
    await waitFor(() => expect(screen.getByRole('button', { name: 'Before' })).toHaveFocus())
    expect(onPicked).not.toHaveBeenCalled()
  })

  describe('reopened while it still animates out', () => {
    // happy-dom runs no animation, so each state names one and the test ends it.
    beforeEach(() => {
      const real = window.getComputedStyle.bind(window)
      vi.spyOn(window, 'getComputedStyle').mockImplementation((el, pseudo) => {
        const { dataset } = el as HTMLElement
        return new Proxy(real(el, pseudo), {
          get: (style, key) =>
            key === 'animationName' && dataset.state
              ? `lorem-${dataset.state}`
              : Reflect.get(style, key),
        })
      })
      return () => vi.restoreAllMocks()
    })
    const endAnimation = () => {
      for (const el of document.querySelectorAll('[data-state="closed"]'))
        fireEvent(
          el,
          Object.assign(new Event('animationend', { bubbles: true }), {
            animationName: 'lorem-closed',
          }),
        )
    }

    it('returns focus on Esc to where it was before the first opening', async () => {
      const dialog = await open()
      fireEvent.keyDown(input(), { key: 'Escape' })
      expect(dialog).toHaveAttribute('data-state', 'closed')
      ctrlK()
      expect(dialog).toHaveAttribute('data-state', 'open')
      fireEvent.keyDown(input(), { key: 'Escape' })
      endAnimation()
      await waitFor(() => expect(screen.getByRole('button', { name: 'Before' })).toHaveFocus())
    })

    it('leaves focus to the picked result on Esc after a pick', async () => {
      const dialog = await open()
      type('lorem')
      await screen.findByText('2 matches')
      fireEvent.keyDown(input(), { key: 'Enter' })
      expect(dialog).toHaveAttribute('data-state', 'closed')
      ctrlK()
      fireEvent.keyDown(input(), { key: 'Escape' })
      endAnimation()
      await waitFor(() => expect(onPicked).toHaveBeenCalledOnce())
    })
  })

  it('opens blank each time and reads afresh', async () => {
    await open()
    type('lorem')
    await screen.findByText('2 matches')
    fireEvent.keyDown(input(), { key: 'Escape' })
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    await open()
    expect(input()).toHaveValue('')
    expect(screen.queryByRole('option')).not.toBeInTheDocument()
    searchMock.mockResolvedValue([builder])
    type('lorem')
    expect(await screen.findByText('1 match')).toBeInTheDocument()
  })
})

describe('results', () => {
  it('says what to type, and reads nothing, while the query is blank', async () => {
    const dialog = await open()
    type('   ')
    expect(within(dialog).getByText(/by name, task or day/)).toHaveTextContent(
      '2026-10-12 or 2026-10-01..2026-10-12',
    )
    expect(within(dialog).getByRole('status')).toBeEmptyDOMElement()
    expect(searchMock).not.toHaveBeenCalled()
  })

  it('lists each match with its kind, chain length, task or path, and days', async () => {
    await open()
    type(' lorem ')
    await screen.findByText('2 matches')
    expect(searchMock).toHaveBeenCalledWith('lorem', 50)
    const [first, second] = options() as [HTMLElement, HTMLElement]
    expect(first).toHaveTextContent('lorem-lead')
    expect(first).toHaveTextContent('orchestrator · 3 links')
    expect(first).toHaveTextContent('/work/lorem')
    expect(first).toHaveTextContent('2026-10-12 to 2026-10-14')
    expect(second).toHaveTextContent('subagent')
    expect(second).not.toHaveTextContent('links')
    expect(second).toHaveTextContent('Lorem ipsum dolor')
  })

  it('says when nothing matches, and when only the newest show', async () => {
    searchMock.mockResolvedValue([])
    await open()
    type('nope')
    expect(await screen.findByText('No matches')).toBeInTheDocument()
    expect(screen.getByText(/by name, task or day/)).toBeInTheDocument()
    searchMock.mockResolvedValue(Array.from({ length: 50 }, (_, i) => searchResult({ id: i + 1 })))
    type('lorem')
    expect(await screen.findByText('Newest 50 matches')).toBeInTheDocument()
  })

  it('reports a failed read', async () => {
    searchMock.mockRejectedValue('database is locked')
    await open()
    type('lorem')
    expect(await screen.findByRole('alert')).toHaveTextContent(
      "Couldn't search the store: database is locked",
    )
    expect(screen.queryByRole('option')).not.toBeInTheDocument()
  })
})

describe('picking', () => {
  it('moves with the arrows and opens with Enter, handing focus on once closed', async () => {
    await open()
    type('lorem')
    await screen.findByText('2 matches')
    expect(chosen()).toHaveTextContent('lorem-lead')
    fireEvent.keyDown(input(), { key: 'ArrowDown' })
    expect(chosen()).toHaveTextContent('lorem-builder')
    fireEvent.keyDown(input(), { key: 'ArrowUp' })
    fireEvent.keyDown(input(), { key: 'ArrowDown' })
    fireEvent.keyDown(input(), { key: 'Enter' })
    expect(onPick).toHaveBeenCalledExactlyOnceWith(builder)
    await waitFor(() => expect(onPicked).toHaveBeenCalledOnce())
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Before' })).not.toHaveFocus()
  })

  it('opens the one clicked', async () => {
    await open()
    type('lorem')
    fireEvent.click(await screen.findByRole('option', { name: /lorem-lead/ }))
    expect(onPick).toHaveBeenCalledExactlyOnceWith(lead)
  })

  it('starts each new search on its first match, also for a screen reader', async () => {
    await open()
    type('lorem')
    await screen.findByText('2 matches')
    expect(input()).toHaveAttribute('aria-activedescendant', chosen().id)
    fireEvent.keyDown(input(), { key: 'ArrowDown' })
    expect(input()).toHaveAttribute('aria-activedescendant', chosen().id)
    searchMock.mockResolvedValue([searchResult({ id: 30, name: 'lorem-new' }), lead, builder])
    type('lorem i')
    await screen.findByText('3 matches')
    expect(chosen()).toHaveTextContent('lorem-new')
    expect(input()).toHaveAttribute('aria-activedescendant', chosen().id)
    type('')
    expect(input()).not.toHaveAttribute('aria-activedescendant')
  })

  it('selects the first match again when the same text is typed again', async () => {
    await open()
    type('l')
    await screen.findByText('2 matches')
    type('')
    searchMock.mockResolvedValue([{ ...lead }, { ...builder }])
    type('l')
    await act(async () => {})
    expect(searchMock).toHaveBeenCalledTimes(2)
    expect(chosen()).toHaveTextContent('lorem-lead')
    expect(input()).toHaveAttribute('aria-activedescendant', chosen().id)
    fireEvent.keyDown(input(), { key: 'Enter' })
    expect(onPick).toHaveBeenCalledExactlyOnceWith(lead)
  })

  it('keeps the last matches while a search runs, but opens none of them', async () => {
    let land!: (r: SearchResult[]) => void
    await open()
    type('lorem')
    await screen.findByText('2 matches')
    searchMock.mockReturnValue(new Promise((r) => (land = r)))
    type('lorem b')
    expect(options()).toHaveLength(2)
    fireEvent.keyDown(input(), { key: 'Enter' })
    expect(onPick).not.toHaveBeenCalled()
    await act(async () => land([builder]))
    fireEvent.keyDown(input(), { key: 'Enter' })
    expect(onPick).toHaveBeenCalledExactlyOnceWith(builder)
  })
})
