import HolixProofs.CoordsProofs
import HolixProofs.TokensProofs
import HolixProofs.CodecProofs
import HolixProofs.LatticeProofs
import HolixProofs.RetrievalProofs
import HolixProofs.PdfProofs

#print axioms HolixProofs.Coords.validate_coordinate_spec
#print axioms HolixProofs.Coords.validate_coordinate_no_panic

#print axioms HolixProofs.Tokens.unfold_token_count_spec
#print axioms HolixProofs.Tokens.unfold_token_count_no_panic
#print axioms HolixProofs.Tokens.unfold_token_count_mono
#print axioms HolixProofs.Tokens.projection_is_only_opaque_spec
#print axioms HolixProofs.Tokens.projection_is_only_opaque_no_panic

#print axioms HolixProofs.Codec.validate_residual_offsets_spec
#print axioms HolixProofs.Codec.apply_residual_patch_spec
#print axioms HolixProofs.Codec.apply_residual_patch_no_panic

#print axioms HolixProofs.Lattice.validate_upward_edge_spec
#print axioms HolixProofs.Lattice.validate_upward_edge_no_panic
#print axioms HolixProofs.Lattice.validate_upward_edge_opaque_exclusion
#print axioms HolixProofs.Lattice.validate_upward_edge_rank_strict
#print axioms HolixProofs.Lattice.is_cross_document_intersection_spec
#print axioms HolixProofs.Lattice.is_cross_document_intersection_no_panic

#print axioms HolixProofs.Retrieval.matches_filter_spec
#print axioms HolixProofs.Retrieval.matches_filter_no_panic
#print axioms HolixProofs.Retrieval.allow_raw_hydration_spec
#print axioms HolixProofs.Retrieval.allow_raw_hydration_discovery_false
#print axioms HolixProofs.Retrieval.allow_raw_hydration_no_panic
#print axioms HolixProofs.Retrieval.pack_within_budget_spec
#print axioms HolixProofs.Retrieval.pack_within_budget_no_panic

#print axioms HolixProofs.Pdf.has_pdf_header_spec
#print axioms HolixProofs.Pdf.has_pdf_header_no_panic
#print axioms HolixProofs.Pdf.validate_pdf_span_spec
#print axioms HolixProofs.Pdf.validate_pdf_span_no_panic
#print axioms HolixProofs.Pdf.check_pdf_access_spec
#print axioms HolixProofs.Pdf.check_pdf_access_no_panic
#print axioms HolixProofs.Pdf.checked_rgb_len_spec
#print axioms HolixProofs.Pdf.checked_rgb_len_no_panic
#print axioms HolixProofs.Pdf.compute_tile_grid_spec
#print axioms HolixProofs.Pdf.compute_tile_grid_no_panic
#print axioms HolixProofs.Pdf.scale_coord_spec
#print axioms HolixProofs.Pdf.map_tile_bbox_spec
#print axioms HolixProofs.Pdf.map_tile_bbox_no_panic
#print axioms HolixProofs.Pdf.pack_needle_window_spec
#print axioms HolixProofs.Pdf.pack_needle_window_no_panic
#print axioms HolixProofs.Pdf.admit_extraction_spec
#print axioms HolixProofs.Pdf.admit_extraction_no_panic
#print axioms HolixProofs.Pdf.admit_extraction_none_disallowed
