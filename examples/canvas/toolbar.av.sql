-- Drag the slider to change the bar and its readout.
IMPORT MODULE avenger.controls.slider;
DECLARE frame INT64 DEFAULT 35 WITH STREAM;

FROM one_row
|> AGGREGATE mark_canvas_rect(
     x => 0, y => 0, width => frame, height => 24,
     fill => '#176b63', coord => canvas(view_box => [100, 24]),
     controls => [
       layout(
         mark_canvas_rect(
           x => 1, y => 1, width => 12, height => 12,
           fill => '#176b63', interactive => FALSE,
           coord => canvas(view_box => [14, 14])
         ),
         item(slider(frame, &frame, domain => [0, 100], step => 1, title => '', readout => FALSE), flex_grow => 1),
         text_box(frame, measure_over => [100]),
         gap => 8, align_items => 'center', classes => ['toolbar']
       )
     ]
   ) AS chart
