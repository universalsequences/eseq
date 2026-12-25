# alez/spore

A joystick of four macros, and a small language for changing how it looks.

## Changing the look

Press **look** at the top of a Spore or Spores tab. Drag knobs, solo or hide a layer, or
view one field of the shader on its own. Click a changed knob's name to put it
back. **save to file** writes the changed knobs into `src/orb.lisp`.

For anything bigger, edit `src/orb.lisp` while the app runs. A save shows at
once. If the edit is broken, the running look stays and the reason goes to
`*lisp-reload*`.

| file | what is in it |
|---|---|
| `orb.lisp` | the look: knobs, shape, and the layers in paint order |
| `layers.lisp` | the layers: halo, skin, glass, pin, film, contours, ripples |
| `fx.lisp` | the parts they are made of: `fx/melt`, `fx/normal`, `fx/glow` … |
| `kit.lisp` | the language: `defpart`, `deflayer`, `deflook` |
| `tweak.lisp` | the panel |

## Recipes

Oil slick: add a layer above the skin.

```lisp
(spore/film :amount 0.7)
```

Sonar: contour lines behind everything, ripples from the orb on top.

```lisp
((spore/contours :amount 0.9)
 (spore/halo …) (spore/skin …) (spore/glass …)
 (spore/ripples :on 1 :level 0.8))
```

A layer of your own, in `orb.lisp` above the `deflook`. `under` is the picture
so far, and every knob and signal of the look is in scope by name.

```lisp
(deflayer scanlines (&key (d body-d) (count 60.0) (amount 0.3))
  (fx/glow under rim-light
    (* amount (fx/dash p.y count) (fx/inside d 0.01))))
```

A knob for it: add `(scan 60 0 200)` to a `:knobs` group and pass
`:count scan`.
