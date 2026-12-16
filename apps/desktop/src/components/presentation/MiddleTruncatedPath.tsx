const graphemes = new Intl.Segmenter()

/** Keep the distinguishing end of a path visible as its available width shrinks. */
export function MiddleTruncatedPath({
  path,
  displayPath,
  className = "",
}: {
  /** Full path for native hover when the caller does not provide a tooltip. */
  path?: string
  displayPath: string
  className?: string
}) {
  const parts = Array.from(graphemes.segment(displayPath))
  const tailLength = Math.min(24, Math.floor(parts.length / 2))
  const split = parts[parts.length - tailLength]?.index ?? displayPath.length
  const prefix = displayPath
    .slice(0, split)
    .replace(/ +$/, (spaces) => "\u00a0".repeat(spaces.length))
  const suffix = displayPath
    .slice(split)
    .replace(/^ +/, (spaces) => "\u00a0".repeat(spaces.length))

  return (
    <span
      className={`inline-flex min-w-0 overflow-hidden whitespace-nowrap ${className}`}
      title={path}
    >
      <span className="sr-only">{displayPath}</span>
      <span aria-hidden className="min-w-0 truncate">
        {prefix}
      </span>
      <span
        aria-hidden
        className="inline-flex max-w-[calc(100%_-_1em)] shrink-0 justify-end overflow-hidden"
      >
        <span className="shrink-0">{suffix}</span>
      </span>
    </span>
  )
}
