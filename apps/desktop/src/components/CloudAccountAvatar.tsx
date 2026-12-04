import { UserRound } from "lucide-react"
import { type ReactNode, useState } from "react"

/** Show the account image or fallback icon in the caller's layout. */
export function CloudAccountAvatar({
  avatarUrl,
  variant,
  children,
}: {
  avatarUrl: string | null | undefined
  variant: "settings" | "onboarding"
  children?: ReactNode
}) {
  return (
    <div
      className={
        variant === "onboarding"
          ? "cloud-identity-icon"
          : "grid size-8 shrink-0 place-items-center rounded-full bg-surface-secondary text-label-secondary"
      }
    >
      <AvatarImage
        key={avatarUrl}
        avatarUrl={avatarUrl}
        fallbackSize={variant === "onboarding" ? 32 : 16}
      />
      {children}
    </div>
  )
}

function AvatarImage({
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
