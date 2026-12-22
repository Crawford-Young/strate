import { act, render, screen } from '@testing-library/react'
import { Inbox } from 'lucide-react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { IconEmptyState, LoadingState } from './States'

afterEach(() => {
  vi.useRealTimers()
})

describe('LoadingState', () => {
  it('is one status saying what loads, its spinner silent', () => {
    vi.useFakeTimers()
    render(<LoadingState message="Loading lorem…" />)
    // Past the spinner's appear delay.
    act(() => void vi.advanceTimersByTime(1000))
    const status = screen.getByRole('status')
    expect(status).toHaveTextContent('Loading lorem…')
    expect(status.querySelector('svg')).not.toBeNull()
  })
})

describe('IconEmptyState', () => {
  it('shows its message under a 24 px icon', () => {
    const { container } = render(<IconEmptyState icon={Inbox} message="No lorem." />)
    expect(screen.getByText('No lorem.')).toBeInTheDocument()
    // Important: the library sizes a direct svg child itself, with a stronger selector.
    expect(container.querySelector('svg')).toHaveClass('size-6!')
  })
})
