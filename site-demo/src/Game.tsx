/* An invented game, drawn flat: something for Attune to stay out of the way of. */
const HEART = "M1 0h2v1h1v1h1V1h1V0h2v1h1v3H8v1H7v1H6v1H5v1H4V7H3V6H2V5H1V4H0V1h1z";
const STARS = [[420, 80], [820, 90], [900, 330], [1400, 110], [1500, 260], [70, 120], [1290, 380], [760, 420], [1240, 70]];
export function Game() {
  return (
    <div className="G" aria-hidden="true">
      <svg viewBox="0 0 1600 900" preserveAspectRatio="xMidYMax slice">
        <rect width="1600" height="900" fill="#1d4e80" />
        <g fill="#cfe4f7">{STARS.map(([x, y]) => <rect key={x} x={x} y={y} width="6" height="6" />)}</g>
        <circle cx="1090" cy="250" r="92" fill="#ffe6a8" /><circle cx="1060" cy="226" r="16" fill="#f3d28a" /><circle cx="1122" cy="284" r="24" fill="#f3d28a" />
        <path d="M0 560h120v-60h110v-70h130v50h150v80h170v-50h120v-90h140v60h110v70h190v-60h150v-50h210v460H0z" fill="#2c6d96" />
        <path d="M0 680h90v-50h170v60h210v-70h130v40h210v60h180v-80h190v50h160v-60h260v360H0z" fill="#1c6a6c" />
        <g fill="#134e50"><path d="M330 690h26v-90h-26zM296 610h94v-36h-20v-34h-54v34h-20z" /><path d="M1210 640h26v-90h-26zM1176 560h94v-36h-20v-34h-54v34h-20z" /></g>
        <path d="M0 800h260v-40h240v50h330v-60h330v44h440v106H0z" fill="#0d3335" />
        <path d="M0 800h260v-40h240v50h330v-60h330v44h440v12h-452v-44H842v60H488v-50H272v40H0z" fill="#6cbf5f" />
        <g transform="translate(985 660)">
          <rect x="6" width="42" height="38" fill="#ffd3a8" /><rect y="-8" width="54" height="16" fill="#d9481f" /><rect x="12" y="-20" width="30" height="14" fill="#d9481f" /><rect x="34" y="16" width="6" height="8" fill="#3b1c0c" />
          <rect x="6" y="38" width="42" height="34" fill="#f7cd4d" /><rect x="6" y="72" width="16" height="18" fill="#3b1c0c" /><rect x="32" y="72" width="16" height="18" fill="#3b1c0c" /><rect x="48" y="44" width="50" height="8" fill="#cfe4f7" />
        </g>
        <g transform="translate(1340 724)" fill="#b8e986"><rect width="70" height="50" y="20" /><rect x="10" y="8" width="50" height="14" /><rect x="14" y="36" width="10" height="12" fill="#0d3335" /><rect x="44" y="36" width="10" height="12" fill="#0d3335" /></g>
      </svg>
      <div className="G-hud">{[1, 1, 1, 0.35].map((o, i) => <svg key={i} viewBox="0 0 9 8" width="30" style={{ opacity: o }}><path d={HEART} fill="#ff5d6c" /></svg>)}</div>
      <div className="G-bar">{["#f7cd4d", "#ff9a62", "#8fe0cf", "", ""].map((c, i) => <i key={i} data-on={i === 0}>{c && <b style={{ background: c }} />}</i>)}</div>
    </div>
  );
}
