import { fireEvent, render, screen } from '@testing-library/react'
import { X } from 'lucide-react'
import { describe, expect, it, vi } from 'vitest'
import { IconButton } from './IconButton'

describe('IconButton', () => {
  it('is named by its label and shows it as a tooltip on focus, until blur', async () => {
    render(<IconButton label="Close lorem" icon={X} onClick={() => {}} />)
    const button = screen.getByRole('button', { name: 'Close lorem' })
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument()
    fireEvent.focus(button)
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Close lorem')
    fireEvent.blur(button)
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument()
  })

  it('presses, and hides its icon from assistive tech', () => {
    const onClick = vi.fn()
    render(<IconButton label="Close lorem" icon={X} onClick={onClick} className="size-7" />)
    const button = screen.getByRole('button', { name: 'Close lorem' })
    fireEvent.click(button)
    expect(onClick).toHaveBeenCalledOnce()
    expect(button).toHaveClass('size-7')
    expect(button.querySelector('svg')).toHaveAttribute('aria-hidden', 'true')
  })
})
