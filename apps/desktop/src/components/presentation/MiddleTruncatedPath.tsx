const graphemes = new Intl.Segmenter()

/** Keep the distinguishing end of a path visible as its available width shrinks. */
export function MiddleTruncatedPath({
  path,
  displayPath,
  className = "",
}: {
  path: string
  displayPath: string
  className?: string
}) {
  const parts = Array.from(graphemes.segment(displayPath))
  const tailLength = Math.min(24, Math.floor(parts.length / 2))
  const split = parts[parts.length - tailLength]?.index ?? displayPath.length

  return (
    <span
      className={`inline-flex min-w-0 overflow-hidden whitespace-nowrap ${className}`}
      title={path}
    >
      <span className="sr-only">{displayPath}</span>
      <span aria-hidden className="min-w-0 truncate">
        {displayPath.slice(0, split)}
      </span>
      <span
        aria-hidden
        className="inline-flex max-w-[calc(100%_-_1em)] shrink-0 justify-end overflow-hidden"
      >
        <span className="shrink-0">{displayPath.slice(split)}</span>
      </span>
    </span>
  )
}
