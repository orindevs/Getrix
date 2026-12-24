// Style load order (docs/08): fonts, Rim tokens (dark), light colourway,
// app base, motion tokens, then component styles.
import "@fontsource/geist-sans/400.css";
import "@fontsource/geist-sans/500.css";
import "@fontsource/geist-sans/600.css";
import "@fontsource/geist-mono/400.css";
import "@fontsource/geist-mono/500.css";
import "../styles/tokens.hallmark-rim.css";
import "../styles/tokens.light.css";
import "../styles/tokens.css";
import "../styles/base.css";
import "../styles/motion.css";
import "../styles/app.css";
import "../styles/concept.css";
// Sonner layout CSS first (was missing: raw numbered black box),
// then Getrix amber-glass overrides.
import "sonner/dist/styles.css";
import "../styles/toast.css";
