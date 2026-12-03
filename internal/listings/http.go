package listings

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/destinations"
	"github.com/google/uuid"
)

type ListingCreator interface {
	CreateListing(
		ctx context.Context,
		hostID uuid.UUID,
		input CreateListingInput,
	) (Listing, error)
}

type ListingPublisher interface {
	PublishListing(ctx context.Context, hostID, listingID uuid.UUID) error
}

type MediaManager interface {
	Setup(ctx context.Context, hostID, listingID uuid.UUID) (Setup, error)
	RequestPhotoUpload(ctx context.Context, hostID, listingID uuid.UUID, contentType string, sizeBytes int64) (PhotoTicket, error)
	AddPhoto(ctx context.Context, hostID, listingID uuid.UUID, key, altText string) (Setup, error)
	RemovePhoto(ctx context.Context, hostID, listingID, photoID uuid.UUID) (Setup, error)
	ReorderPhotos(ctx context.Context, hostID, listingID uuid.UUID, photoIDs []uuid.UUID) (Setup, error)
	SetPrice(ctx context.Context, hostID, listingID uuid.UUID, nightlyCents int) (Setup, error)
	SetRules(ctx context.Context, hostID, listingID uuid.UUID, rules []HouseRule) (Setup, error)
	SetMinimumNights(ctx context.Context, hostID, listingID uuid.UUID, nights int) (Setup, error)
}

type HTTPHandler struct {
	listingCreator ListingCreator
	publisher      ListingPublisher
	publicReader   PublicListingReader
	manager        MediaManager
	hostReader     HostListingReader
	searcher       ListingSearcher
	resolver       DestinationResolver
	suggester      DestinationSuggester
	featured       FeaturedReader
}

func NewHTTPHandler(listingCreator ListingCreator) *HTTPHandler {
	return &HTTPHandler{listingCreator: listingCreator}
}

func (handler *HTTPHandler) WithPublisher(publisher ListingPublisher) *HTTPHandler {
	handler.publisher = publisher
	return handler
}

func (handler *HTTPHandler) PublishListing(w http.ResponseWriter, r *http.Request) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeListingError(w, http.StatusUnauthorized, "authentication required")
		return
	}
	listingID, err := uuid.Parse(r.PathValue("listing_id"))
	if err != nil {
		writeListingError(w, http.StatusNotFound, "listing not found")
		return
	}
	err = handler.publisher.PublishListing(r.Context(), hostID, listingID)
	switch {
	case errors.Is(err, ErrListingNotFound):
		writeListingError(w, http.StatusNotFound, "listing not found")
	case errors.Is(err, ErrNotListingOwner), errors.Is(err, ErrVerificationRequired),
		errors.Is(err, ErrPriceRequired), errors.Is(err, ErrPhotoRequired), errors.Is(err, ErrPmsRequired):
		writeListingError(w, http.StatusForbidden, err.Error())
	case errors.Is(err, ErrDuplicateListing):
		writeListingError(w, http.StatusConflict, err.Error())
	case errors.Is(err, ErrPhotosRefused):
		writeListingError(w, http.StatusUnprocessableEntity, err.Error())
	case errors.Is(err, ErrPhotoCheckFailed):
		slog.Error("publish listing photo screening", "error", err)
		writeListingError(w, http.StatusServiceUnavailable, "we could not check your photos right now, try again")
	case err != nil:
		slog.Error("publish listing", "error", err)
		writeListingError(w, http.StatusInternalServerError, "could not publish listing")
	default:
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]string{"id": listingID.String(), "status": string(Published)})
	}
}

func (handler *HTTPHandler) WithHostReader(reader HostListingReader) *HTTPHandler {
	handler.hostReader = reader
	return handler
}

func (handler *HTTPHandler) ListHostListings(w http.ResponseWriter, r *http.Request) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeListingError(w, http.StatusUnauthorized, "authentication required")
		return
	}
	found, err := handler.hostReader.ListForHost(r.Context(), hostID)
	if err != nil {
		slog.Error("list host listings", "error", err)
		writeListingError(w, http.StatusInternalServerError, "could not load your listings")
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "private, no-store")
	_ = json.NewEncoder(w).Encode(map[string][]HostListing{"listings": found})
}

func (handler *HTTPHandler) WithFeatured(reader FeaturedReader) *HTTPHandler {
	handler.featured = reader
	return handler
}

func (handler *HTTPHandler) Featured(w http.ResponseWriter, r *http.Request) {
	params := r.URL.Query()
	minTier, ok := PlacementMinTier(params.Get("placement"))
	if !ok {
		writeListingError(w, http.StatusBadRequest, "placement must be search, map, home or saved")
		return
	}
	limit := 0
	if raw := params.Get("limit"); raw != "" {
		parsed, err := strconv.Atoi(raw)
		if err != nil {
			writeListingError(w, http.StatusBadRequest, "limit must be a number")
			return
		}
		limit = parsed
	}
	found, err := handler.featured.ListFeatured(r.Context(), minTier, limit)
	if err != nil {
		slog.Error("list featured listings", "error", err)
		writeListingError(w, http.StatusInternalServerError, "could not load featured stays")
		return
	}
	writePublicJSON(w, http.StatusOK, map[string]any{"listings": found})
}

func (handler *HTTPHandler) WithPublicReader(reader PublicListingReader) *HTTPHandler {
	handler.publicReader = reader
	return handler
}

type CreateListingRequest struct {
	Title            string                      `json:"title"`
	Description      string                      `json:"description"`
	Address          Address                     `json:"address"`
	Type             ListingType                 `json:"type"`
	PropertyType     PropertyType                `json:"property_type"`
	MaxGuests        int                         `json:"max_guests"`
	MinimumAgeToBook int                         `json:"minimum_age_to_book"`
	Bedrooms         int                         `json:"bedrooms"`
	Beds             int                         `json:"beds"`
	Bathrooms        float64                     `json:"bathrooms"`
	Amenities        []Amenity                   `json:"amenities"`
	Photos           []CreateListingPhotoRequest `json:"photos"`
	Rules            []HouseRule                 `json:"rules"`
}

type CreateListingPhotoRequest struct {
	ObjectKey string `json:"object_key"`
	AltText   string `json:"alt_text,omitempty"`
	Position  int    `json:"position"`
}

func (handler *HTTPHandler) CreateListing(w http.ResponseWriter, r *http.Request) {
	hostID, ok := accounts.UserID(r.Context())

	if !ok {
		writeListingError(w, http.StatusUnauthorized, "authentication required")
		return
	}

	var request CreateListingRequest
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<20))
	decoder.DisallowUnknownFields()

	if err := decoder.Decode(&request); err != nil {
		writeListingError(w, http.StatusBadRequest, "invalid JSON request")
		return
	}

	if err := decoder.Decode(&struct{}{}); err != io.EOF {
		writeListingError(w, http.StatusBadRequest, "request body must contain one JSON object")
		return
	}

	photos := make([]CreateListingPhotoInput, len(request.Photos))
	for index, photo := range request.Photos {
		photos[index] = CreateListingPhotoInput(photo)
	}

	listing, err := handler.listingCreator.CreateListing(r.Context(), hostID, CreateListingInput{
		Title: request.Title, Description: request.Description, Address: request.Address,
		Type: request.Type, PropertyType: request.PropertyType, MaxGuests: request.MaxGuests,
		MinimumAgeToBook: request.MinimumAgeToBook, Bedrooms: request.Bedrooms,
		Beds: request.Beds, Bathrooms: request.Bathrooms, Amenities: request.Amenities,
		Photos: photos, Rules: request.Rules,
	})

	if errors.Is(err, ErrInvalidListing) {
		writeListingError(w, http.StatusBadRequest, err.Error())
		return
	}

	if err != nil {
		slog.Error("create listing", "error", err)
		writeListingError(w, http.StatusInternalServerError, "could not create listing")
		return
	}

	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Location", "/api/v1/listings/"+listing.ID.String())
	w.WriteHeader(http.StatusCreated)
	_ = json.NewEncoder(w).Encode(listing)
}

func writeListingError(w http.ResponseWriter, status int, message string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]string{"error": message})
}

func (handler *HTTPHandler) ListListings(w http.ResponseWriter, r *http.Request) {
	listings, err := handler.publicReader.ListPublished(r.Context())
	if err != nil {
		slog.Error("list published listings", "error", err)
		writeListingError(w, http.StatusInternalServerError, "could not load listings")
		return
	}
	writePublicJSON(w, http.StatusOK, map[string]any{"listings": listings})
}

func (handler *HTTPHandler) GetListing(w http.ResponseWriter, r *http.Request) {
	id, err := uuid.Parse(r.PathValue("listing_id"))
	if err != nil {
		writeListingError(w, http.StatusBadRequest, "invalid listing id")
		return
	}
	listing, err := handler.publicReader.GetPublished(r.Context(), id)
	if errors.Is(err, ErrListingNotFound) {
		writeListingError(w, http.StatusNotFound, "listing not found")
		return
	}
	if err != nil {
		slog.Error("get published listing", "error", err, "listing_id", id)
		writeListingError(w, http.StatusInternalServerError, "could not load listing")
		return
	}
	writePublicJSON(w, http.StatusOK, listing)
}

func (handler *HTTPHandler) Cover(w http.ResponseWriter, r *http.Request) {
	id, err := uuid.Parse(r.PathValue("listing_id"))
	if err != nil {
		writeListingError(w, http.StatusBadRequest, "invalid listing id")
		return
	}
	listing, err := handler.publicReader.GetPublished(r.Context(), id)
	if err != nil && !errors.Is(err, ErrListingNotFound) {
		slog.Error("get listing cover", "error", err, "listing_id", id)
		writeListingError(w, http.StatusInternalServerError, "could not load photo")
		return
	}
	if err != nil || len(listing.Photos) == 0 || listing.Photos[0].URL == "" {
		writeListingError(w, http.StatusNotFound, "photo not found")
		return
	}
	w.Header().Set("Cache-Control", "public, max-age=60")
	http.Redirect(w, r, listing.Photos[0].URL, http.StatusFound)
}

func writePublicJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "public, max-age=60")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}

func (handler *HTTPHandler) WithMedia(manager MediaManager) *HTTPHandler {
	handler.manager = manager
	return handler
}

func (handler *HTTPHandler) GetSetup(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	setup, err := handler.manager.Setup(r.Context(), hostID, listingID)
	writeMediaResult(w, http.StatusOK, setup, err)
}

func (handler *HTTPHandler) RequestPhotoUpload(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	var request struct {
		ContentType string `json:"content_type"`
		SizeBytes   int64  `json:"size_bytes"`
	}
	if !decodeMediaBody(w, r, &request) {
		return
	}
	ticket, err := handler.manager.RequestPhotoUpload(r.Context(), hostID, listingID, request.ContentType, request.SizeBytes)
	writeMediaResult(w, http.StatusCreated, ticket, err)
}

func (handler *HTTPHandler) AddPhoto(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	var request struct {
		PhotoKey string `json:"photo_key"`
		AltText  string `json:"alt_text"`
	}
	if !decodeMediaBody(w, r, &request) {
		return
	}
	setup, err := handler.manager.AddPhoto(r.Context(), hostID, listingID, request.PhotoKey, request.AltText)
	writeMediaResult(w, http.StatusCreated, setup, err)
}

func (handler *HTTPHandler) RemovePhoto(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	photoID, err := uuid.Parse(r.PathValue("photo_id"))
	if err != nil {
		writeListingError(w, http.StatusNotFound, ErrPhotoNotFound.Error())
		return
	}
	setup, err := handler.manager.RemovePhoto(r.Context(), hostID, listingID, photoID)
	writeMediaResult(w, http.StatusOK, setup, err)
}

func (handler *HTTPHandler) ReorderPhotos(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	var request struct {
		PhotoIDs []uuid.UUID `json:"photo_ids"`
	}
	if !decodeMediaBody(w, r, &request) {
		return
	}
	setup, err := handler.manager.ReorderPhotos(r.Context(), hostID, listingID, request.PhotoIDs)
	writeMediaResult(w, http.StatusOK, setup, err)
}

func (handler *HTTPHandler) SetPrice(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	var request struct {
		NightlyCents int `json:"nightly_cents"`
	}
	if !decodeMediaBody(w, r, &request) {
		return
	}
	setup, err := handler.manager.SetPrice(r.Context(), hostID, listingID, request.NightlyCents)
	writeMediaResult(w, http.StatusOK, setup, err)
}

func (handler *HTTPHandler) SetMinimumNights(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	var request struct {
		MinimumNights int `json:"minimum_nights"`
	}
	if !decodeMediaBody(w, r, &request) {
		return
	}
	setup, err := handler.manager.SetMinimumNights(r.Context(), hostID, listingID, request.MinimumNights)
	writeMediaResult(w, http.StatusOK, setup, err)
}

func (handler *HTTPHandler) SetRules(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	var request struct {
		Rules []HouseRule `json:"rules"`
	}
	if !decodeMediaBody(w, r, &request) {
		return
	}
	setup, err := handler.manager.SetRules(r.Context(), hostID, listingID, request.Rules)
	writeMediaResult(w, http.StatusOK, setup, err)
}

func hostAndListing(w http.ResponseWriter, r *http.Request) (uuid.UUID, uuid.UUID, bool) {
	hostID, ok := accounts.UserID(r.Context())
	if !ok {
		writeListingError(w, http.StatusUnauthorized, "authentication required")
		return uuid.Nil, uuid.Nil, false
	}
	listingID, err := uuid.Parse(r.PathValue("listing_id"))
	if err != nil {
		writeListingError(w, http.StatusNotFound, "listing not found")
		return uuid.Nil, uuid.Nil, false
	}
	return hostID, listingID, true
}

func decodeMediaBody(w http.ResponseWriter, r *http.Request, into any) bool {
	decoder := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<16))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(into); err != nil {
		writeListingError(w, http.StatusBadRequest, "invalid JSON request")
		return false
	}
	if err := decoder.Decode(&struct{}{}); err != io.EOF {
		writeListingError(w, http.StatusBadRequest, "request body must contain one JSON object")
		return false
	}
	return true
}

func mediaErrorStatus(err error) int {
	switch {
	case errors.Is(err, ErrListingNotFound), errors.Is(err, ErrPhotoNotFound):
		return http.StatusNotFound
	case errors.Is(err, ErrNotListingOwner):
		return http.StatusForbidden
	case errors.Is(err, ErrPhotoAlreadyAdded), errors.Is(err, ErrTooManyPhotos), errors.Is(err, ErrLastPhoto):
		return http.StatusConflict
	case errors.Is(err, ErrPhotoRejected), errors.Is(err, ErrInvalidPhotoKey), errors.Is(err, ErrPhotoNotUploaded),
		errors.Is(err, ErrInvalidPrice), errors.Is(err, ErrInvalidListing), errors.Is(err, ErrPhotoOrderMismatch),
		errors.Is(err, ErrInvalidMinimumNights):
		return http.StatusBadRequest
	case errors.Is(err, ErrPhotoNotAllowed), errors.Is(err, ErrPhotoTooLargeToCheck), errors.Is(err, ErrDuplicatePhoto):
		return http.StatusUnprocessableEntity
	case errors.Is(err, ErrUploadsDisabled), errors.Is(err, ErrPhotoCheckFailed):
		return http.StatusServiceUnavailable
	}
	return http.StatusInternalServerError
}

func writeMediaResult(w http.ResponseWriter, status int, body any, err error) {
	if err != nil {
		code := mediaErrorStatus(err)
		message := err.Error()
		if errors.Is(err, ErrPhotoCheckFailed) {
			slog.Error("listing photo screening", "error", err)
			message = ErrPhotoCheckFailed.Error()
		}
		if code == http.StatusInternalServerError {
			slog.Error("listing media", "error", err)
			message = "could not complete request"
		}
		writeListingError(w, code, message)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}

func (handler *HTTPHandler) DeleteListing(w http.ResponseWriter, r *http.Request) {
	hostID, listingID, ok := hostAndListing(w, r)
	if !ok {
		return
	}
	deleter, ok := handler.listingCreator.(ListingDeleter)
	if !ok {
		writeListingError(w, http.StatusNotFound, "deleting listings is not available")
		return
	}
	err := deleter.DeleteListing(r.Context(), hostID, listingID)
	switch {
	case errors.Is(err, ErrListingNotFound):
		writeListingError(w, http.StatusNotFound, "listing not found")
	case errors.Is(err, ErrNotListingOwner):
		writeListingError(w, http.StatusForbidden, "only the host can delete this listing")
	case errors.Is(err, ErrListingInUse):
		writeListingError(w, http.StatusConflict, err.Error())
	case err != nil:
		slog.Error("Delete listing", "error", err)
		writeListingError(w, http.StatusInternalServerError, "could not delete listing")
	default:
		w.WriteHeader(http.StatusNoContent)
	}
}

func (handler *HTTPHandler) WithSearch(searcher ListingSearcher, resolver DestinationResolver, suggester DestinationSuggester) *HTTPHandler {
	handler.searcher = searcher
	handler.resolver = resolver
	handler.suggester = suggester
	return handler
}

// Search answers GET /api/v1/listings/search?q=&bbox=&guests=&check_in=&check_out=.
// q is resolved to a destination on the server. bbox (west,south,east,north) is
// "search this area" and replaces the destination's area.
func (handler *HTTPHandler) Search(w http.ResponseWriter, r *http.Request) {
	params := r.URL.Query()
	filter, err := searchFilterFrom(params)
	if err != nil {
		writeListingError(w, http.StatusBadRequest, err.Error())
		return
	}
	response := searchResponse{Status: SearchOK, Listings: []PublicListing{}}
	text := strings.TrimSpace(params.Get("q"))
	if len(text) > maxSearchTextLength {
		writeListingError(w, http.StatusBadRequest, "search is too long")
		return
	}
	if text != "" && filter.Area == nil {
		destination, err := handler.resolver.Resolve(r.Context(), text)
		switch {
		case errors.Is(err, destinations.ErrUnknownDestination):
			response.Status = SearchUnknownDestination
			response.Suggestions, _ = handler.suggester.Suggest(r.Context(), text)
			writeSearchJSON(w, response)
			return
		case errors.Is(err, destinations.ErrGeocoderUnavailable):
			response.Status = SearchGeocoderUnavailable
			writeSearchJSON(w, response)
			return
		case err != nil:
			slog.Error("resolve search destination", "error", err)
			writeListingError(w, http.StatusInternalServerError, "could not search")
			return
		}
		response.Destination = &destination
		filter.Region = destination.Region
		filter.Center = &SearchPoint{Latitude: destination.Center.Latitude, Longitude: destination.Center.Longitude}
		if destination.Area != nil {
			filter.Area = &SearchBox{West: destination.Area.West, South: destination.Area.South, East: destination.Area.East, North: destination.Area.North}
		}
	}
	result, err := handler.searcher.Search(r.Context(), filter)
	if err != nil {
		slog.Error("search listings", "error", err)
		writeListingError(w, http.StatusInternalServerError, "could not search")
		return
	}
	response.Listings, response.Counts = result.Listings, result.Counts
	switch {
	case result.Counts.InArea == 0:
		response.Status = SearchNoListingsInArea
	case result.Counts.FitGuests == 0:
		response.Status = SearchTooManyGuests
	case result.Counts.Matching == 0:
		response.Status = SearchUnavailableForDates
	}
	writeSearchJSON(w, response)
}

func searchFilterFrom(params map[string][]string) (SearchFilter, error) {
	get := func(key string) string {
		if values := params[key]; len(values) > 0 {
			return strings.TrimSpace(values[0])
		}
		return ""
	}
	filter := SearchFilter{}
	if raw := get("bbox"); raw != "" {
		parts := strings.Split(raw, ",")
		if len(parts) != 4 {
			return filter, errors.New("bbox must be west,south,east,north")
		}
		numbers := [4]float64{}
		for index, part := range parts {
			value, err := strconv.ParseFloat(strings.TrimSpace(part), 64)
			if err != nil {
				return filter, errors.New("bbox must be west,south,east,north")
			}
			numbers[index] = value
		}
		box := SearchBox{West: numbers[0], South: numbers[1], East: numbers[2], North: numbers[3]}
		if box.South < -90 || box.North > 90 || box.South > box.North || box.West < -180 || box.East > 180 || box.West > box.East {
			return filter, errors.New("bbox is outside the map")
		}
		filter.Area = &box
		filter.Center = &SearchPoint{Latitude: (box.South + box.North) / 2, Longitude: (box.West + box.East) / 2}
	}
	if raw := get("guests"); raw != "" {
		guests, err := strconv.Atoi(raw)
		if err != nil || guests < 1 || guests > maxSearchGuests {
			return filter, errors.New("guests must be between 1 and 50")
		}
		filter.Guests = guests
	}
	checkIn, checkOut := get("check_in"), get("check_out")
	if (checkIn == "") != (checkOut == "") {
		return filter, errors.New("send both check_in and check_out")
	}
	if checkIn != "" {
		start, startErr := time.Parse(time.DateOnly, checkIn)
		end, endErr := time.Parse(time.DateOnly, checkOut)
		if startErr != nil || endErr != nil || !end.After(start) || end.Sub(start) > maxSearchNights*24*time.Hour {
			return filter, errors.New("dates must be YYYY-MM-DD with check_out after check_in")
		}
		filter.CheckIn, filter.CheckOut = &start, &end
	}
	return filter, nil
}

func writeSearchJSON(w http.ResponseWriter, response searchResponse) {
	writePublicJSON(w, http.StatusOK, response)
}
