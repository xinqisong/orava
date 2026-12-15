/** Never construct this URL from a stored filename, text or generic Blob hash. */
export function clipImageUrl(id: string, token?: string): string {
  const windows = /Windows/i.test(navigator.userAgent)
  const prefix = windows ? 'http://orava.localhost/clip-image/' : 'orava://clip-image/'
  return prefix + encodeURIComponent(id) + (token ? '/' + encodeURIComponent(token) : '')
}

export function clipThumbnailUrl(id: string): string {
  return clipImageUrl(id) + '/thumb'
}
