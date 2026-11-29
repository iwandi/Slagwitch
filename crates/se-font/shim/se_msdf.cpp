// C shim over msdfgen (core + FreeType extension) for crates/se-font: fonts, glyph shapes,
// kerning, shapes built from segments, and multi-channel + true signed distance fields (MTSDF).
// Shapes are normalized, oriented (outside negative) and edge-colored when created, so the
// generator reads them only and may run on several threads at once.
#include <msdfgen.h>
#include <msdfgen-ext.h>
#include <core/ShapeDistanceFinder.h>
#include <cstdint>
#include <cstring>

using namespace msdfgen;

struct SeFont {
    FreetypeHandle *ft;
    FontHandle *font;
};

static void finish(Shape *s) {
    s->normalize();
    if (s->contours.empty()) return;
    // a point well outside the bounds must be outside (negative): else the winding is reversed
    Shape::Bounds b = s->getBounds();
    Point2 outer(b.l - (b.r - b.l) - 1, b.b - (b.t - b.b) - 1);
    if (SimpleTrueShapeDistanceFinder::oneShotDistance(*s, outer) > 0) {
        for (Contour &c : s->contours) c.reverse();
    }
    edgeColoringInkTrap(*s, 3.0, 0);
}

extern "C" {

SeFont *se_font_open(const uint8_t *data, int len) {
    FreetypeHandle *ft = initializeFreetype();
    if (!ft) return nullptr;
    FontHandle *font = loadFontData(ft, data, len);
    if (!font) {
        deinitializeFreetype(ft);
        return nullptr;
    }
    return new SeFont{ft, font};
}

void se_font_close(SeFont *f) {
    if (!f) return;
    destroyFont(f->font);
    deinitializeFreetype(f->ft);
    delete f;
}

// Sets a variation axis of a variable font ("wght", "wdth", ...); 0 if the font has none.
int se_font_axis(SeFont *f, const char *tag, double value) {
    if (std::strlen(tag) != 4) return 0;
    FontVariationAxis::Tag t(tag);
    return setFontVariationAxis(f->ft, f->font, t, value) ? 1 : 0;
}

// out: ascender, descender, line height, underline y, underline thickness (em units)
int se_font_metrics(SeFont *f, double *out) {
    FontMetrics m;
    if (!getFontMetrics(m, f->font, FONT_SCALING_EM_NORMALIZED)) return 0;
    out[0] = m.ascenderY;
    out[1] = m.descenderY;
    out[2] = m.lineHeight;
    out[3] = m.underlineY;
    out[4] = m.underlineThickness;
    return 1;
}

// The shape of codepoint `cp` (null if the font has no glyph for it); its advance in em.
Shape *se_font_glyph(SeFont *f, uint32_t cp, double *advance) {
    GlyphIndex gi;
    if (!getGlyphIndex(gi, f->font, cp) || gi.getIndex() == 0) return nullptr;
    Shape *s = new Shape();
    if (!loadGlyph(*s, f->font, gi, FONT_SCALING_EM_NORMALIZED, advance)) {
        delete s;
        return nullptr;
    }
    finish(s);
    return s;
}

int se_font_kerning(SeFont *f, uint32_t a, uint32_t b, double *k) {
    return getKerning(*k, f->font, (unicode_t)a, (unicode_t)b, FONT_SCALING_EM_NORMALIZED) ? 1 : 0;
}

// Builds a shape from segments: records of 9 floats (degree 0 = start a contour, 1 line,
// 2 quadratic, 3 cubic; then up to four points p0..p3, p0 of each segment the previous end).
Shape *se_shape_build(const float *rec, int n) {
    Shape *s = new Shape();
    Contour *c = nullptr;
    for (int i = 0; i < n; ++i) {
        const float *r = rec + 9 * i;
        Point2 p0(r[1], r[2]), p1(r[3], r[4]), p2(r[5], r[6]), p3(r[7], r[8]);
        switch ((int)r[0]) {
        case 0: c = &s->addContour(); break;
        case 1: if (c) c->addEdge(EdgeHolder(p0, p1)); break;
        case 2: if (c) c->addEdge(EdgeHolder(p0, p1, p2)); break;
        case 3: if (c) c->addEdge(EdgeHolder(p0, p1, p2, p3)); break;
        default: break;
        }
    }
    finish(s);
    return s;
}

void se_shape_free(Shape *s) { delete s; }

// left, bottom, right, top; 0 if the shape is empty
int se_shape_bounds(const Shape *s, double *out) {
    if (s->contours.empty()) return 0;
    double l = 1e30, b = 1e30, r = -1e30, t = -1e30;
    s->bound(l, b, r, t);
    if (l > r) return 0;
    out[0] = l;
    out[1] = b;
    out[2] = r;
    out[3] = t;
    return 1;
}

// Segments of the shape (the records se_shape_build takes); returns how many there are and
// writes at most `cap`.
int se_shape_segments(const Shape *s, float *out, int cap) {
    int n = 0;
    auto put = [&](int deg, const Point2 *p) {
        if (n < cap) {
            float *r = out + 9 * n;
            std::memset(r, 0, 9 * sizeof(float));
            r[0] = (float)deg;
            for (int k = 0; k < deg + 1 && deg > 0; ++k) {
                r[1 + 2 * k] = (float)p[k].x;
                r[2 + 2 * k] = (float)p[k].y;
            }
        }
        ++n;
    };
    for (const Contour &c : s->contours) {
        put(0, nullptr);
        for (const EdgeHolder &e : c.edges) put(e->type(), e->controlPoints());
    }
    return n;
}

// MTSDF of the shape into `out` (RGBA floats, row `stride` floats apart, row 0 at the top):
// pixel = scale * (shape + translate); `range` is the distance range in shape units.
void se_shape_mtsdf(const Shape *s, float *out, int w, int h, int stride, double sx, double sy, double tx, double ty, double range) {
    BitmapSection<float, 4> section(out, w, h, stride, Y_DOWNWARD);
    SDFTransformation t(Projection(Vector2(sx, sy), Vector2(tx, ty)), DistanceMapping(Range(range)));
    generateMTSDF(section, *s, t);
}

}
