import { UserRound } from "lucide-react"
import { useState } from "react"

/**
 * Show the account image when it loads and the user icon otherwise.
 * Key this component by URL to reset image state when the account image changes.
 */
export function CloudAccountAvatar({
  avatarUrl,
  fallbackSize,
}: {
  avatarUrl: string | null | undefined
  fallbackSize: number
}) {
  const [image, setImage] = useState<"loading" | "loaded" | "failed">("loading")
  return (
    <>
      {image !== "loaded" && <UserRound size={fallbackSize} aria-hidden />}
      {avatarUrl && image !== "failed" && (
        <img
          className="size-full rounded-[inherit] object-cover"
          src={avatarUrl}
          alt=""
          referrerPolicy="no-referrer"
          hidden={image !== "loaded"}
          onLoad={() => setImage("loaded")}
          onError={() => setImage("failed")}
        />
      )}
    </>
  )
}
