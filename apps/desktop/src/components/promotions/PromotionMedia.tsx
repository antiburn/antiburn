import { useCallback, useRef, useState, useSyncExternalStore } from "react"
import { preload } from "react-dom"
import type { PromotionDefinition } from "../../promotions/types"

type Media = NonNullable<PromotionDefinition["screens"]["announcement"]["media"]>

function canAnimateImage(): boolean {
  return !window.matchMedia("(prefers-reduced-motion: reduce)").matches
}

function subscribeImageMotion(listener: () => void): () => void {
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)")
  reduced.addEventListener("change", listener)
  return () => {
    reduced.removeEventListener("change", listener)
  }
}

function lightTheme(): boolean {
  const theme = document.documentElement.dataset.theme
  return (
    theme === "light" ||
    (theme !== "dark" && !window.matchMedia("(prefers-color-scheme: dark)").matches)
  )
}

function subscribeTheme(listener: () => void): () => void {
  const system = window.matchMedia("(prefers-color-scheme: dark)")
  const observer = new MutationObserver(listener)
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme"],
  })
  system.addEventListener("change", listener)
  return () => {
    observer.disconnect()
    system.removeEventListener("change", listener)
  }
}

export function PromotionMedia({ media }: { media: Media }) {
  const light = useSyncExternalStore(subscribeTheme, lightTheme, () => false)
  const source = light && media.light ? { ...media.light, alt: media.alt } : media
  return (
    <PromotionMediaContent
      key={`${source.src}:${source.poster ?? ""}:${source.loop?.src ?? ""}:${source.loop?.after_ms ?? ""}`}
      media={source}
    />
  )
}

function PromotionMediaContent({ media }: { media: Media }) {
  const [failed, setFailed] = useState(false)
  const [looping, setLooping] = useState(false)
  const loopTimer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const animateImage = useSyncExternalStore(subscribeImageMotion, canAnimateImage, () => false)
  const clearLoopTimer = useCallback(() => {
    if (loopTimer.current !== null) clearTimeout(loopTimer.current)
    loopTimer.current = null
  }, [])
  const attach = useCallback(
    (node: HTMLImageElement | null) => (node ? clearLoopTimer : undefined),
    [clearLoopTimer],
  )
  // Start the delay when the intro loads. Preload the continuation while it plays.
  const startLoop = () => {
    if (!media.loop) return
    clearLoopTimer()
    preload(media.loop.src, { as: "image" })
    loopTimer.current = setTimeout(() => {
      loopTimer.current = null
      setLooping(true)
    }, media.loop.after_ms)
  }
  const motionSource = looping && media.loop ? media.loop.src : media.src
  const imageSource = media.poster && (failed || !animateImage) ? media.poster : motionSource
  return (
    <div className="promotion-media" role="img" aria-label={media.alt}>
      <img
        ref={attach}
        src={imageSource}
        onLoad={media.loop && !looping && !failed && animateImage ? startLoop : undefined}
        // A broken poster has no further fallback, so it must not set the flag.
        onError={
          media.poster && !failed && animateImage
            ? () => {
                clearLoopTimer()
                setFailed(true)
              }
            : undefined
        }
        alt=""
        aria-hidden="true"
      />
    </div>
  )
}
