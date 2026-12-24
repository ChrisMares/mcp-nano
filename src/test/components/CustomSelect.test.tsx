import { render, screen, fireEvent } from '@testing-library/react'
import { describe, it, expect, vi } from 'vitest'
import CustomSelect from '@/components/ui/CustomSelect'
import type { SelectOption } from '@/components/ui/CustomSelect'

const options: SelectOption[] = [
  { value: 'a', label: 'Alpha' },
  { value: 'b', label: 'Beta' },
  { value: 'c', label: 'Gamma' },
]

describe('CustomSelect', () => {
  it('opens, selects an option, and closes', () => {
    const onChange = vi.fn()
    render(<CustomSelect value="a" onChange={onChange} options={options} />)

    fireEvent.click(screen.getByRole('combobox'))
    expect(screen.getAllByRole('option')).toHaveLength(3)

    fireEvent.mouseDown(screen.getByText('Gamma'))
    expect(onChange).toHaveBeenCalledWith('c')
    expect(screen.queryAllByRole('option')).toHaveLength(0)
  })

  it('ignores clicks on disabled options', () => {
    const onChange = vi.fn()
    const opts: SelectOption[] = [
      { value: 'a', label: 'Alpha' },
      { value: 'b', label: 'Beta', disabled: true },
    ]
    render(<CustomSelect value="a" onChange={onChange} options={opts} />)
    fireEvent.click(screen.getByRole('combobox'))
    fireEvent.mouseDown(screen.getByText('Beta'))
    expect(onChange).not.toHaveBeenCalled()
  })

  it('supports keyboard navigation, selection, and Escape dismissal', () => {
    const onChange = vi.fn()
    render(<CustomSelect value="a" onChange={onChange} options={options} />)
    const trigger = screen.getByRole('combobox')

    fireEvent.keyDown(trigger, { key: 'Enter' })
    fireEvent.keyDown(trigger, { key: 'ArrowDown' })
    fireEvent.keyDown(trigger, { key: 'Enter' })
    expect(onChange).toHaveBeenCalledWith('b')

    fireEvent.click(trigger)
    expect(screen.getAllByRole('option')).toHaveLength(3)
    fireEvent.keyDown(trigger, { key: 'Escape' })
    expect(screen.queryAllByRole('option')).toHaveLength(0)
  })
})
