import { act, render, screen, within } from '@testing-library/react'
import { axe } from 'jest-axe'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { notices, onStoreChanged, type Notice } from './api'
import { Notices } from './Notices'

vi.mock('./api', () => ({ notices: vi.fn(), onStoreChanged: vi.fn() }))

const noticesMock = vi.mocked(notices)

const database: Notice = {
  id: 'database',
  title: 'The database was damaged.',
  place: 'The old file is kept: /work/data/strate.db.damaged-20261223-101010',
  detail: 'SQLite says: file is not a database',
}
const hooks: Notice = {
  id: 'hooks',
  title: 'Hooks are off.',
  place: null,
  detail: 'Port 47615 is taken.',
}

let storeChanged: () => void

beforeEach(() => {
  noticesMock.mockReset().mockResolvedValue([])
  vi.mocked(onStoreChanged)
    .mockReset()
    .mockImplementation((callback) => {
      storeChanged = callback
      return Promise.resolve(() => {})
    })
})

const show = async (list: Notice[]) => {
  noticesMock.mockResolvedValue(list)
  const view = render(<Notices />)
  await act(async () => {})
  return view
}

describe('Notices', () => {
  it('is an empty status with nothing wrong, there before anything is announced', async () => {
    await show([])
    expect(screen.getByRole('status')).toBeEmptyDOMElement()
  })

  it('says every notice in one status: what is wrong, then the detail', async () => {
    await show([database, hooks])
    const status = screen.getByRole('status')
    const items = within(status).getAllByRole('listitem')
    expect(items).toHaveLength(2)
    expect(items[0]).toHaveTextContent(database.title)
    expect(items[0]).toHaveTextContent(database.detail)
    expect(items[0]).toHaveTextContent('/work/data/strate.db.damaged-20261223-101010')
    expect(items[1]).toHaveTextContent(hooks.title)
    // One live region: a nested alert would be read twice.
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('marks each with an icon the reader skips, so colour is never the only sign', async () => {
    await show([hooks])
    const icon = screen.getByRole('listitem').querySelector('svg')
    expect(icon).toHaveAttribute('aria-hidden', 'true')
  })

  it('keeps a long path whole and selectable', async () => {
    await show([database])
    const item = screen.getByRole('listitem')
    expect(item).toHaveClass('select-text', 'wrap-anywhere')
    expect(item.querySelector('.truncate')).toBeNull()
  })

  it('puts the path over a detail that is capped and scrolls by keyboard too', async () => {
    const long = 'CREATE TABLE lorem (ipsum TEXT);\n'.repeat(200)
    await show([{ ...database, detail: long }])
    const detail = screen.getByRole('group', { name: 'The database was damaged.' })
    expect(detail.textContent).toBe(long)
    expect(detail).toHaveClass('max-h-24', 'overflow-y-auto')
    expect(detail).toHaveAttribute('tabindex', '0')
    // The library's description is a <p>, which cannot hold a box.
    expect(detail.closest('p')).toBeNull()
    const place = screen.getByText(/strate\.db\.damaged-/)
    expect(place.compareDocumentPosition(detail)).toBe(Node.DOCUMENT_POSITION_FOLLOWING)
    expect(detail).not.toContainElement(place)
  })

  it('leaves the app half the window however many there are', async () => {
    await show([hooks, database])
    expect(screen.getByRole('status')).toHaveClass('max-h-1/2', 'overflow-y-auto')
  })

  it('reads the list again when the store changes, and clears with its cause', async () => {
    await show([])
    noticesMock.mockResolvedValue([hooks])
    await act(async () => storeChanged())
    expect(screen.getByRole('listitem')).toHaveTextContent(hooks.title)
    noticesMock.mockResolvedValue([])
    await act(async () => storeChanged())
    expect(screen.getByRole('status')).toBeEmptyDOMElement()
  })

  it('takes the trouble that ended away and leaves the one that stands', async () => {
    const registry: Notice = {
      id: 'registry',
      title: 'Lorem ipsum.',
      place: null,
      detail: 'Dolor.',
    }
    const write: Notice = { id: 'write', title: 'Sit amet.', place: '/work/db', detail: 'Elit.' }
    await show([registry, write])
    expect(screen.getAllByRole('listitem')).toHaveLength(2)
    noticesMock.mockResolvedValue([write])
    await act(async () => storeChanged())
    expect(screen.getByRole('listitem')).toHaveTextContent(write.title)
    noticesMock.mockResolvedValue([])
    await act(async () => storeChanged())
    expect(screen.queryByRole('listitem')).not.toBeInTheDocument()
  })

  it('shows nothing when the list cannot be read', async () => {
    noticesMock.mockRejectedValue(new Error('lorem'))
    render(<Notices />)
    await act(async () => {})
    expect(screen.getByRole('status')).toBeEmptyDOMElement()
  })

  it('has no axe violations', async () => {
    const { container } = await show([database, hooks])
    const results = await axe(container)
    expect(results.passes.length).toBeGreaterThan(0)
    expect(results.violations).toEqual([])
  })
})
