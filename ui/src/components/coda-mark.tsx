import type { SVGProps } from 'react'

/**
 * The coda sign (𝄌) from music notation: where the player jumps to the
 * ending. Drawn as SVG because few fonts carry U+1D10C.
 */
export function CodaMark(props: SVGProps<SVGSVGElement>) {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true" {...props}>
      {/* Engraved style: heavy sides, hairline top and bottom. */}
      <path
        fill="currentColor"
        fillRule="evenodd"
        d="M12 4a6.6 8 0 1 0 0 16a6.6 8 0 1 0 0-16Zm0 1.2a3.9 6.8 0 1 1 0 13.6a3.9 6.8 0 1 1 0-13.6Z"
      />
      <path stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" d="M12 1v22M2 12h20" />
    </svg>
  )
}
