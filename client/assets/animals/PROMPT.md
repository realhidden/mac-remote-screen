# Making the animal sprites

Every animal in `client/src/ui/names.rs` has a sprite: `<animal>.spr`, drawn once with the body
in neutral greys and recoloured at runtime (`client/src/ui/sprite.rs`).

1. Generate it with the ChatGPT image tool, attaching an isometric pixel-art reference for style,
   output into `gen/<animal>/`. The prompt, with ANIMAL, BODY and MARKINGS from `animals.txt`:

   > Create an 8-bit style isometric pixel-art sprite of a ANIMAL, in the same art style as the
   > attached reference (crisp pixel art with hard pixel edges, isometric 2:1 projection, dark navy
   > 1-pixel outlines, flat shading with 3-4 tone ramps).
   > Strict requirements (the sprite will be recoloured by software):
   > - The BODY must be drawn ONLY in neutral greys (pure grey, no hue at all): a ramp of about
   >   4 greys from light (#e6e6e6) to dark (#6e6e6e). No other colours on the body.
   > - MARKINGS
   > - Outline: dark navy (#1b1f3a), 1 pixel, all around the animal.
   > - Background: a single flat pure black (#000000). NO ground, NO tile, NO base, NO shadow,
   >   nothing under or around the animal.
   > - One animal, full body, three-quarter isometric view facing left, centered, filling most of
   >   the square canvas.
   > - No text, no watermark.

   Black background: the sprite sits on the black standby screen, so the generator's soft edges
   fade into it instead of leaving a coloured fringe.
2. `python3 client/assets/animals/sheet.py /tmp/sheet.png [r,g,b]` moves the newest
   `gen/<animal>/*.png` to `<animal>-source.png`, runs `prep.py` on every animal and draws them all
   in one colour: fur must follow the colour, markings, beaks and eyes must not.
3. New animal names also go into `SPRITES` in `client/src/ui/sprite.rs` (a test checks every name
   in names.rs has one).

The `*-source.png` originals are in git (palette PNGs, ~10 MB together), so any sprite can be rebuilt.
