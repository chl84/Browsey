import { describe, expect, it } from 'vitest'
import { isUnderMount, normalizePath, parentPath } from './utils'

describe('path helpers', () => {
  it('keeps a backslash in Linux and cloud names', () => {
    expect(normalizePath('/home/me/AC\\DC/')).toBe('/home/me/AC\\DC')
    expect(parentPath('/home/me/AC\\DC')).toBe('/home/me')
    expect(parentPath('/home/me/AC\\DC/back.flac')).toBe('/home/me/AC\\DC')
    expect(normalizePath('rclone://work/AC\\DC')).toBe('rclone://work/AC\\DC')
    expect(isUnderMount('/media/AC\\DC', '/media/AC')).toBe(false)
  })

  it('still reads a backslash as a separator in Windows paths', () => {
    expect(normalizePath('C:\\Users\\me\\')).toBe('C:/Users/me')
    expect(normalizePath('C:\\')).toBe('C:/')
    expect(parentPath('C:\\Users')).toBe('C:/')
    expect(parentPath('\\\\server\\share\\docs')).toBe('//server/share')
    expect(isUnderMount('D:\\Photos\\2024', 'D:\\Photos')).toBe(true)
  })
})
