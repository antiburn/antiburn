/** Match the native opener scope for bundled promotion links. */
export function isAllowedPromotionUrl(url: URL): boolean {
  return (
    url.protocol === "https:" &&
    !url.username &&
    !url.password &&
    ((url.origin === "https://github.com" && url.pathname.startsWith("/antiburn/antiburn/")) ||
      url.href === "https://antiburn.com/for/teams/" ||
      url.href ===
        "https://dash.antiburn.com/sign-up?case=teams&utm_source=desktop&utm_medium=in_app&utm_campaign=antiburn_cloud&utm_content=start_for_free")
  )
}
